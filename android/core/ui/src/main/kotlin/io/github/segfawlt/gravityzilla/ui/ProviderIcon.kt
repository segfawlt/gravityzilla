// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui

import androidx.compose.foundation.Image
import androidx.compose.material3.LocalContentColor
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ColorFilter
import androidx.compose.ui.graphics.isSpecified
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.clearAndSetSemantics

/**
 * A provider logo rendered from native VectorDrawables via [BrandDrawableMap].
 */
@Composable
fun ProviderIcon(
    providerID: String,
    modifier: Modifier = Modifier,
    canonical: String? = null,
    tint: Color = Color.Unspecified,
) {
    val name = remember(providerID, canonical) { ProviderIcon.assetName(providerID, canonical) }
    TemplateAssetImage(name, modifier, tint)
}

object ProviderIcon {
    fun assetName(providerID: String, canonical: String? = null): String {
        val candidates = listOfNotNull(
            providerID,
            canonical,
            if (providerID.startsWith("console-")) providerID.drop(8) else null,
        )
        return candidates.map { "provider-$it" }.firstOrNull(BrandAssets::exists) ?: "provider-synthetic"
    }

    val available: Set<String> = setOf(
        "302ai", "abacus", "aihubmix", "alibaba-cn", "alibaba", "amazon-bedrock", "anthropic",
        "azure-cognitive-services", "azure", "bailing", "baseten", "berget", "cerebras", "chutes",
        "claude-agent", "cloudferro-sherlock", "cloudflare-ai-gateway", "cloudflare-workers-ai",
        "cohere", "cortecs", "deepinfra", "deepseek", "digitalocean", "evroc", "fastrouter",
        "fireworks-ai", "firmware", "friendli", "github-copilot", "github-models", "gitlab",
        "google-ai-plan", "google-vertex-anthropic", "google-vertex", "google", "groq", "helicone",
        "huggingface", "iflowcn", "inception", "inference", "io-net", "jiekou", "kilo",
        "kimi-for-coding", "kuae-cloud-coding-plan", "llama", "lmstudio", "lucidquery", "meganova",
        "minimax-cn-coding-plan", "minimax-cn", "minimax-coding-plan", "minimax", "mistral", "moark",
        "modelscope", "moonshotai-cn", "moonshotai", "morph", "nano-gpt", "nebius", "nova",
        "novita-ai", "nvidia", "ollama-cloud", "openai", "opencode-go", "opencode", "openrouter",
        "ovhcloud", "perplexity", "poe", "privatemode-ai", "qihang-ai", "qiniu-ai", "requesty",
        "sap-ai-core", "scaleway", "siliconflow-cn", "siliconflow", "stackit", "stepfun",
        "submodel", "synthetic", "togetherai", "upstage", "v0", "venice", "vercel", "vivgrid",
        "vultr", "wandb", "xai", "xiaomi", "zai-coding-plan", "zai", "zenmux",
        "zhipuai-coding-plan", "zhipuai",
    )
}

object BrandAssets {
    val mcp: Set<String> = setOf(
        "atlassian", "cloudflare", "docker", "figma", "github", "googlechrome", "linear",
        "notion", "playwright", "postgresql", "sentry", "slack", "stripe", "supabase",
    )

    fun exists(asset: String): Boolean = when {
        asset.startsWith("provider-") -> asset.removePrefix("provider-") in ProviderIcon.available
        asset.startsWith("mcp-") -> asset.removePrefix("mcp-") in mcp
        else -> false
    }
}

@Composable
fun TemplateAssetImage(
    asset: String,
    modifier: Modifier = Modifier,
    tint: Color = Color.Unspecified,
) {
    val color = if (tint.isSpecified) tint else LocalContentColor.current
    val drawableRes = BrandDrawableMap.drawableFor(asset) ?: R.drawable.provider_synthetic
    Image(
        painter = painterResource(drawableRes),
        contentDescription = null,
        modifier = modifier.clearAndSetSemantics {},
        contentScale = ContentScale.Fit,
        colorFilter = ColorFilter.tint(color),
    )
}
