use std::ffi::CString;
use std::io;
use std::net::IpAddr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

pub fn validate_worktree_slug(slug: &str) -> Result<(), String> {
    if slug.is_empty() || slug.len() > 64 || !slug.is_ascii() {
        return Err("invalid worktree slug length or encoding".to_string());
    }
    if slug.starts_with('-')
        || slug.starts_with('.')
        || slug.ends_with('.')
        || slug.contains("..")
        || slug.to_ascii_lowercase().ends_with(".lock")
    {
        return Err(
            "worktree slug cannot start with '-' or '.', end with '.' or '.lock', or contain '..'"
                .to_string(),
        );
    }
    let b = slug.as_bytes();
    if !b[0].is_ascii_alphanumeric()
        || !b
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(*c, b'.' | b'_' | b'-'))
    {
        return Err("worktree slug contains disallowed characters".to_string());
    }
    Ok(())
}

fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                mapped.is_loopback()
            } else {
                v6.is_loopback()
            }
        }
    }
}

pub fn verify_tailscale_http_auth(
    remote_ip: IpAddr,
    funnel_headers_count: usize,
    user_login_headers: &[String],
    expected_owner_login: Option<&str>,
) -> Result<String, u16> {
    if !is_loopback_ip(remote_ip) || funnel_headers_count > 0 {
        return Err(403);
    }
    let expected = expected_owner_login
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(503u16)?;
    if user_login_headers.len() != 1 {
        return Err(403);
    }
    let raw_actual = &user_login_headers[0];
    if raw_actual.chars().any(char::is_control) {
        return Err(403);
    }
    let actual = raw_actual.trim();
    if actual.is_empty() || !actual.eq_ignore_ascii_case(expected) {
        return Err(403);
    }
    Ok(actual.to_string())
}

fn verify_regular_single_link(fd: &OwnedFd) -> Result<libc::stat, String> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    let rc = unsafe { libc::fstat(fd.as_raw_fd(), st.as_mut_ptr()) };
    if rc != 0 {
        return Err(format!("fstat failed: {}", io::Error::last_os_error()));
    }
    let st = unsafe { st.assume_init() };
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err("target is not a regular file".to_string());
    }
    if st.st_nlink != 1 {
        return Err(format!("refusing hardlinked file (st_nlink={})", st.st_nlink));
    }
    Ok(st)
}

fn open_regular_nofollow_under_roots(
    path: &Path,
    allowed_roots: &[PathBuf],
    flags: libc::c_int,
    mode: libc::c_uint,
) -> Result<(OwnedFd, libc::stat), String> {
    if allowed_roots.is_empty() {
        return Err("allowed_roots cannot be empty".to_string());
    }
    if !path.is_absolute() {
        return Err("path must be absolute".to_string());
    }
    if path.as_os_str().as_bytes().contains(&0) {
        return Err("path contains NUL byte".to_string());
    }

    let mut matched: Option<(PathBuf, PathBuf)> = None;
    for root in allowed_roots {
        let Ok(canon_root) = std::fs::canonicalize(root) else {
            continue;
        };
        if let Ok(rel) = path
            .strip_prefix(&canon_root)
            .or_else(|_| path.strip_prefix(root))
        {
            matched = Some((canon_root, rel.to_path_buf()));
            break;
        }
    }
    let Some((canon_root, rel)) = matched else {
        return Err("path escapes allowed_roots".to_string());
    };

    let mut segments: Vec<CString> = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(name) => {
                let c_name = CString::new(name.as_bytes())
                    .map_err(|_| "path contains NUL byte".to_string())?;
                segments.push(c_name);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("path traversal component rejected".to_string());
            }
        }
    }
    if segments.is_empty() {
        return Err("path has no file name".to_string());
    }

    let c_root = CString::new(canon_root.as_os_str().as_bytes())
        .map_err(|_| "root contains NUL byte".to_string())?;
    let root_raw = unsafe {
        libc::open(
            c_root.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if root_raw < 0 {
        return Err(format!("open root failed: {}", io::Error::last_os_error()));
    }
    let mut cur_fd = unsafe { OwnedFd::from_raw_fd(root_raw) };

    for seg in &segments[..segments.len() - 1] {
        let next_raw = unsafe {
            libc::openat(
                cur_fd.as_raw_fd(),
                seg.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if next_raw < 0 {
            return Err(format!(
                "openat directory failed: {}",
                io::Error::last_os_error()
            ));
        }
        cur_fd = unsafe { OwnedFd::from_raw_fd(next_raw) };
    }

    let leaf = &segments[segments.len() - 1];
    let leaf_raw = unsafe { libc::openat(cur_fd.as_raw_fd(), leaf.as_ptr(), flags, mode) };
    if leaf_raw < 0 {
        return Err(format!("openat file failed: {}", io::Error::last_os_error()));
    }
    let leaf_fd = unsafe { OwnedFd::from_raw_fd(leaf_raw) };
    let st = verify_regular_single_link(&leaf_fd)?;
    Ok((leaf_fd, st))
}

fn read_fd_bounded(fd: &OwnedFd, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        if out.len() > max_bytes {
            return Err("file exceeds max_bytes".to_string());
        }
        let to_read = (max_bytes.saturating_sub(out.len()).saturating_add(1)).min(buf.len());
        let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), to_read) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("read failed: {err}"));
        }
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n as usize]);
        if out.len() > max_bytes {
            return Err("file exceeds max_bytes".to_string());
        }
    }
    Ok(out)
}

pub fn read_regular_file_nofollow(
    path: &Path,
    allowed_roots: &[PathBuf],
    max_bytes: usize,
) -> Result<String, String> {
    let (fd, _) = open_regular_nofollow_under_roots(
        path,
        allowed_roots,
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        0,
    )?;

    let out = read_fd_bounded(&fd, max_bytes)?;
    String::from_utf8(out).map_err(|_| "file is not valid UTF-8".to_string())
}

pub fn read_regular_file_tail_nofollow(
    path: &Path,
    allowed_roots: &[PathBuf],
    max_tail_bytes: usize,
) -> Result<String, String> {
    read_regular_file_tail_nofollow_checked(path, allowed_roots, max_tail_bytes)
        .map(|(text, _)| text)
}

pub fn read_regular_file_tail_nofollow_checked(
    path: &Path,
    allowed_roots: &[PathBuf],
    max_tail_bytes: usize,
) -> Result<(String, bool), String> {
    if max_tail_bytes == 0 {
        return Ok((String::new(), false));
    }
    let (fd, st) = open_regular_nofollow_under_roots(
        path,
        allowed_roots,
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        0,
    )?;
    let size = u64::try_from(st.st_size).unwrap_or(0);
    let tail_u64 = u64::try_from(max_tail_bytes).unwrap_or(u64::MAX);
    let mut seeked = false;
    if size > tail_u64 {
        let offset = (size - tail_u64) as libc::off_t;
        let rc = unsafe { libc::lseek(fd.as_raw_fd(), offset, libc::SEEK_SET) };
        if rc < 0 {
            return Err(format!("lseek failed: {}", io::Error::last_os_error()));
        }
        seeked = true;
    }

    let raw = read_fd_bounded(&fd, max_tail_bytes.saturating_add(4096))?;
    if !seeked {
        return String::from_utf8(raw)
            .map(|s| (s, false))
            .map_err(|_| "file is not valid UTF-8".to_string());
    }
    if let Some(nl) = raw.iter().position(|&b| b == b'\n') {
        let aligned = &raw[nl + 1..];
        return Ok((String::from_utf8_lossy(aligned).into_owned(), true));
    }
    // Single unbroken line exceeding max_tail_bytes: advance past any partial leading UTF-8 bytes.
    let mut start = 0usize;
    while start < raw.len() && (raw[start] & 0b1100_0000) == 0b1000_0000 {
        start += 1;
    }
    Ok((String::from_utf8_lossy(&raw[start..]).into_owned(), true))
}

pub fn write_regular_file_nofollow(
    path: &Path,
    content: &[u8],
    allowed_roots: &[PathBuf],
) -> Result<(), String> {
    let (fd, _) = open_regular_nofollow_under_roots(
        path,
        allowed_roots,
        libc::O_WRONLY | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        0o600 as libc::c_uint,
    )?;

    loop {
        let rc = unsafe { libc::ftruncate(fd.as_raw_fd(), 0) };
        if rc == 0 {
            break;
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(format!("ftruncate failed: {err}"));
        }
    }

    let mut written = 0usize;
    while written < content.len() {
        let slice = &content[written..];
        let n = unsafe { libc::write(fd.as_raw_fd(), slice.as_ptr().cast(), slice.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("write failed: {err}"));
        }
        written += n as usize;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::os::unix::fs::symlink;

    fn unique_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agy-sec-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn slug_and_tailscale_adversarial() {
        assert!(validate_worktree_slug("feat-android_1.2").is_ok());
        assert!(validate_worktree_slug("").is_err());
        assert!(validate_worktree_slug("-bad").is_err());
        assert!(validate_worktree_slug(".hidden").is_err());
        assert!(validate_worktree_slug("a..b").is_err());
        assert!(validate_worktree_slug("a/b").is_err());
        assert!(validate_worktree_slug("feat.lock").is_err());
        assert!(validate_worktree_slug("FEAT.LOCK").is_err());

        let v4_loop = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let mapped_loop = IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped());
        let mapped_ext = IpAddr::V6(Ipv4Addr::new(10, 0, 0, 1).to_ipv6_mapped());
        let v6_loop = IpAddr::V6(Ipv6Addr::LOCALHOST);

        assert_eq!(
            verify_tailscale_http_auth(
                mapped_loop,
                0,
                &["ME@tail.net".into()],
                Some("me@tail.net")
            ),
            Ok("ME@tail.net".into())
        );
        assert_eq!(
            verify_tailscale_http_auth(v6_loop, 0, &["me@tail.net".into()], Some("me@tail.net")),
            Ok("me@tail.net".into())
        );
        assert_eq!(
            verify_tailscale_http_auth(mapped_ext, 0, &["me@tail.net".into()], Some("me@tail.net")),
            Err(403)
        );
        assert_eq!(
            verify_tailscale_http_auth(v4_loop, 1, &["me@tail.net".into()], Some("me@tail.net")),
            Err(403)
        );
        assert_eq!(
            verify_tailscale_http_auth(
                v4_loop,
                0,
                &["a@t".into(), "b@t".into()],
                Some("a@t")
            ),
            Err(403)
        );
        assert_eq!(
            verify_tailscale_http_auth(v4_loop, 0, &["bad\r\nlogin".into()], Some("bad")),
            Err(403)
        );
        assert_eq!(
            verify_tailscale_http_auth(v4_loop, 0, &["a@t".into()], None),
            Err(503)
        );
        assert_eq!(
            verify_tailscale_http_auth(v4_loop, 0, &[], Some("a@t")),
            Err(403)
        );
    }

    #[test]
    fn openat_nofollow_rejects_relative_symlink_hardlink_parent_escape_prefix_and_fifo() {
        let base = unique_dir("base");
        let root = base.join("root");
        let root_evil = base.join("root-evil");
        let outside = unique_dir("outside");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::create_dir_all(&root_evil).unwrap();
        fs::write(root_evil.join("pwn.txt"), b"evil").unwrap();

        let roots = std::slice::from_ref(&root);
        assert_eq!(
            read_regular_file_nofollow(Path::new("sub/ok.txt"), roots, 64),
            Err("path must be absolute".to_string())
        );
        assert!(read_regular_file_nofollow(&root_evil.join("pwn.txt"), roots, 64).is_err());

        let target = root.join("sub/ok.txt");
        write_regular_file_nofollow(&target, b"hello", roots).unwrap();
        assert_eq!(read_regular_file_nofollow(&target, roots, 64).unwrap(), "hello");
        assert!(read_regular_file_nofollow(&target, roots, 2).is_err());

        let sym = root.join("sym.txt");
        symlink(&target, &sym).unwrap();
        assert!(read_regular_file_nofollow(&sym, roots, 64).is_err());
        assert!(write_regular_file_nofollow(&sym, b"x", roots).is_err());

        let victim = outside.join("victim.txt");
        fs::write(&victim, b"HARDLINK_VICTIM_INTACT").unwrap();
        let hard = root.join("hard_victim.txt");
        fs::hard_link(&victim, &hard).unwrap();
        assert!(read_regular_file_nofollow(&hard, roots, 64).is_err());
        assert!(write_regular_file_nofollow(&hard, b"OVERWRITE", roots).is_err());
        assert_eq!(fs::read_to_string(&victim).unwrap(), "HARDLINK_VICTIM_INTACT");

        let esc_dir = root.join("escape");
        symlink(&outside, &esc_dir).unwrap();
        assert!(read_regular_file_nofollow(&esc_dir.join("victim.txt"), roots, 64).is_err());
        assert!(write_regular_file_nofollow(&esc_dir.join("victim.txt"), b"x", roots).is_err());
        assert_eq!(fs::read_to_string(&victim).unwrap(), "HARDLINK_VICTIM_INTACT");

        let fifo = root.join("pipe");
        let c_fifo = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        assert!(read_regular_file_nofollow(&fifo, roots, 64).is_err());
        assert!(write_regular_file_nofollow(&fifo, b"x", roots).is_err());

        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn tail_nofollow_reads_large_jsonl_and_skips_partial_utf8_first_line() {
        let root = unique_dir("tail");
        let roots = std::slice::from_ref(&root);
        let big = root.join("transcript.jsonl");
        let mut content = String::new();
        for i in 0..200 {
            content.push_str(&format!("{{\"seq\":{i},\"msg\":\"🦀 line {i} padding-padding-padding\"}}\n"));
        }
        fs::write(&big, content.as_bytes()).unwrap();

        let tail = read_regular_file_tail_nofollow(&big, roots, 512).unwrap();
        assert!(!tail.is_empty());
        assert!(tail.len() <= 512);
        for line in tail.lines() {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            assert!(v["seq"].as_u64().unwrap() > 150);
        }

        let sym = root.join("sym.jsonl");
        symlink(&big, &sym).unwrap();
        assert!(read_regular_file_tail_nofollow(&sym, roots, 512).is_err());

        let _ = fs::remove_dir_all(&root);
    }
}
