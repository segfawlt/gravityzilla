use std::io;

#[tokio::main]
async fn main() -> io::Result<()> {
    agy_hub::run_daemon().await
}
