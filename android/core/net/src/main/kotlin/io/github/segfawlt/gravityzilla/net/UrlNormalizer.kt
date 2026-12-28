package io.github.segfawlt.gravityzilla.net

import okhttp3.HttpUrl.Companion.toHttpUrlOrNull

const val DEFAULT_REMOTE_HTTPS_PORT: Int = 9443

private val LOOPBACK_CLEARTEXT_HOSTS = setOf(
    "127.0.0.1",
    "localhost",
    "::1",
    "[::1]",
    "10.0.2.2",
)

fun normalizeHubBaseUrl(rawInput: String): Result<String> {
    val trimmed = rawInput.trim().trimEnd('/')
    if (trimmed.isEmpty()) {
        return Result.failure(IllegalArgumentException("Server address must not be empty"))
    }
    val withScheme = when {
        trimmed.startsWith("https://", ignoreCase = true) ||
            trimmed.startsWith("http://", ignoreCase = true) -> trimmed
        else -> "https://$trimmed"
    }
    val parsed = withScheme.toHttpUrlOrNull()
        ?: return Result.failure(IllegalArgumentException("Invalid server URL: $rawInput"))

    if (parsed.username.isNotEmpty() || parsed.password.isNotEmpty()) {
        return Result.failure(
            IllegalArgumentException(
                "Remove embedded Basic Auth credentials; Tailscale identity authenticates connections",
            ),
        )
    }

    if (parsed.scheme == "http" && parsed.host.lowercase() !in LOOPBACK_CLEARTEXT_HOSTS) {
        return Result.failure(
            IllegalArgumentException(
                "Plaintext http:// is only allowed on loopback; use https://${parsed.host}:$DEFAULT_REMOTE_HTTPS_PORT over Tailscale",
            ),
        )
    }

    val authority = withScheme
        .substringAfter("://")
        .substringBefore('/')
        .substringBefore('?')
        .substringBefore('#')
    val explicitPort = Regex(":(\\d+)$").containsMatchIn(authority)

    val finalUrl = if (!explicitPort && parsed.scheme == "https") {
        parsed.newBuilder().port(DEFAULT_REMOTE_HTTPS_PORT).build()
    } else {
        parsed
    }
    return Result.success(finalUrl.toString().trimEnd('/'))
}
