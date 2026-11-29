package com.phonecam.camera.ui.components

import android.content.res.Configuration
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.OpenInNew
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.UriHandler
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.withLink
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import java.net.URI
import com.phonecam.camera.R
import com.phonecam.camera.ui.theme.PhoneCamShapes
import com.phonecam.camera.ui.theme.PhoneCamStudioTheme
import com.phonecam.camera.update.GitHubUpdateChecker
import com.phonecam.camera.update.UpdateCheckState
import com.phonecam.camera.update.UpdateErrorReason

/**
 * Software Updates card for the Diagnostics screen.
 *
 * Strictly user-initiated: PhoneCam never polls GitHub or any external server
 * in the background.
 */
@Composable
fun UpdateCard(
    appVersion: String,
    updateState: UpdateCheckState,
    onCheckForUpdates: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val uriHandler = LocalUriHandler.current
    val configuration = LocalConfiguration.current
    val studio = PhoneCamStudioTheme.colors
    val currentDisplayVersion = GitHubUpdateChecker.formatDisplayVersion(appVersion)
    val isChecking = updateState is UpdateCheckState.Checking

    SectionCard(
        title = stringResource(R.string.section_updates),
        subtitle = stringResource(R.string.updates_subtitle),
        modifier = modifier,
    ) {
        LabeledValue(
            label = stringResource(R.string.updates_current_version),
            value = currentDisplayVersion,
        )

        when (updateState) {
            UpdateCheckState.Idle -> Unit

            UpdateCheckState.Checking -> {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .semantics { liveRegion = LiveRegionMode.Polite },
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    CircularProgressIndicator(
                        modifier = Modifier.size(16.dp),
                        strokeWidth = 2.dp,
                        color = MaterialTheme.colorScheme.primary,
                    )
                    Text(
                        text = stringResource(R.string.updates_checking),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }

            is UpdateCheckState.UpToDate -> {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .semantics { liveRegion = LiveRegionMode.Polite },
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Icon(
                        imageVector = Icons.Filled.CheckCircle,
                        contentDescription = null,
                        tint = studio.live,
                        modifier = Modifier.size(18.dp),
                    )
                    Text(
                        text = stringResource(
                            R.string.updates_up_to_date,
                            GitHubUpdateChecker.formatDisplayVersion(updateState.latestTag),
                        ),
                        style = MaterialTheme.typography.bodyMedium,
                        color = studio.live,
                    )
                }
            }

            is UpdateCheckState.UpdateAvailable -> {
                val release = updateState.release
                val displayTag = GitHubUpdateChecker.formatDisplayVersion(release.tagName)
                val publishedDate = GitHubUpdateChecker.formatPublishedDate(release.publishedAt)

                Hairline()

                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .semantics { liveRegion = LiveRegionMode.Polite },
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = stringResource(R.string.updates_available_title),
                                style = MaterialTheme.typography.titleSmall,
                                color = MaterialTheme.colorScheme.onSurface,
                            )
                            if (publishedDate.isNotEmpty()) {
                                Text(
                                    text = stringResource(R.string.updates_published_on, publishedDate),
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        }
                        StatusToken(
                            text = displayTag,
                            state = TokenState.InUse,
                        )
                    }

                    if (release.name.isNotBlank() &&
                        !release.name.equals(release.tagName, ignoreCase = true) &&
                        !release.name.equals(displayTag, ignoreCase = true)
                    ) {
                        Text(
                            text = release.name,
                            style = MaterialTheme.typography.labelLarge,
                            color = MaterialTheme.colorScheme.onSurface,
                        )
                    }

                    SectionLabel(stringResource(R.string.updates_changelog_label))

                    val changelogScroll = rememberScrollState()
                    val isLandscape = configuration.orientation == Configuration.ORIENTATION_LANDSCAPE
                    val maxChangelogHeight = if (isLandscape) {
                        (configuration.screenHeightDp * 0.40f).dp.coerceIn(110.dp, 180.dp)
                    } else {
                        (configuration.screenHeightDp * 0.34f).dp.coerceIn(140.dp, 240.dp)
                    }
                    InsetWell(
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        val rawBody = release.body.ifBlank {
                            stringResource(R.string.updates_changelog_empty)
                        }
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .heightIn(max = maxChangelogHeight)
                                .verticalScroll(changelogScroll),
                        ) {
                            ChangelogMarkdown(body = rawBody)
                        }
                    }

                    Button(
                        onClick = {
                            if (isSafeMarkdownHttpsUrl(release.htmlUrl)) {
                                runCatching { uriHandler.openUri(release.htmlUrl) }
                            }
                        },
                        shape = PhoneCamShapes.Field,
                        contentPadding = PaddingValues(horizontal = 16.dp, vertical = 10.dp),
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Icon(
                            imageVector = Icons.AutoMirrored.Filled.OpenInNew,
                            contentDescription = null,
                            modifier = Modifier.size(18.dp),
                        )
                        Spacer(Modifier.width(8.dp))
                        Text(stringResource(R.string.action_download_github))
                    }
                }
            }

            is UpdateCheckState.Error -> {
                val message = when (updateState.reason) {
                    UpdateErrorReason.Network -> stringResource(R.string.updates_error_network)
                    UpdateErrorReason.RateLimited -> stringResource(R.string.updates_error_rate_limited)
                    UpdateErrorReason.NoRelease -> stringResource(R.string.updates_error_no_release)
                    UpdateErrorReason.ServerError -> stringResource(
                        R.string.updates_error_server,
                        updateState.detail ?: "?",
                    )
                    UpdateErrorReason.InvalidResponse -> stringResource(R.string.updates_error_invalid_response)
                }
                Text(
                    text = message,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.error,
                    modifier = Modifier
                        .fillMaxWidth()
                        .semantics { liveRegion = LiveRegionMode.Polite },
                )
            }
        }

        OutlinedButton(
            onClick = onCheckForUpdates,
            enabled = !isChecking,
            shape = PhoneCamShapes.Field,
            border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline),
            contentPadding = PaddingValues(horizontal = 16.dp, vertical = 10.dp),
            modifier = Modifier.fillMaxWidth(),
        ) {
            Icon(
                imageVector = Icons.Filled.Refresh,
                contentDescription = null,
                modifier = Modifier.size(18.dp),
            )
            Spacer(Modifier.width(8.dp))
            Text(stringResource(R.string.action_check_updates))
        }
    }
}

internal sealed interface ChangelogBlock {
    data class Heading(val level: Int, val text: String) : ChangelogBlock
    data class Bullet(val indentLevel: Int, val text: String) : ChangelogBlock
    data class Numbered(val indentLevel: Int, val number: Int, val text: String) : ChangelogBlock
    data class Paragraph(val text: String) : ChangelogBlock
    data object Divider : ChangelogBlock
}

internal sealed interface ChangelogInlineSpan {
    data class Text(val text: String) : ChangelogInlineSpan
    data class Bold(val text: String) : ChangelogInlineSpan
    data class Code(val text: String) : ChangelogInlineSpan
    data class Link(val label: String, val url: String) : ChangelogInlineSpan
}

private val NUMBERED_LIST_REGEX = Regex("^(\\d+)\\.\\s+(.+)$")
private val TRAILING_URL_PUNCTUATION = setOf('.', ',', ';', ':', '!', '?')

/**
 * Validates that a Markdown link target is strictly `https://` with a non-empty host
 * and no embedded credentials or whitespace.
 */
internal fun isSafeMarkdownHttpsUrl(url: String): Boolean {
    val trimmed = url.trim()
    if (!trimmed.startsWith("https://", ignoreCase = true)) return false
    if (trimmed.any { it.isWhitespace() || it.isISOControl() }) return false
    return runCatching {
        val uri = URI(trimmed)
        uri.scheme.equals("https", ignoreCase = true) &&
            !uri.host.isNullOrBlank() &&
            uri.userInfo == null
    }.getOrDefault(false)
}

private fun isHorizontalRule(trimmed: String): Boolean {
    val compact = trimmed.replace(" ", "")
    if (compact.length < 3) return false
    val marker = compact[0]
    if (marker != '-' && marker != '*' && marker != '_') return false
    return compact.all { it == marker }
}

/**
 * Structured parser for GitHub Releases Markdown notes supporting `#`..`####` headings,
 * nested `-`/`*`/`•` bullets, numbered lists (`1.`, `2.`, ...), and `---` horizontal rules.
 */
internal fun parseChangelogBlocks(body: String): List<ChangelogBlock> {
    val result = mutableListOf<ChangelogBlock>()
    for (rawLine in body.replace("\r\n", "\n").lineSequence()) {
        val trimmed = rawLine.trim()
        if (trimmed.isEmpty()) continue
        var leadingSpaces = 0
        for (ch in rawLine) {
            when (ch) {
                ' ' -> leadingSpaces += 1
                '\t' -> leadingSpaces += 2
                else -> break
            }
        }
        val indentLevel = (leadingSpaces / 2).coerceIn(0, 4)

        val numberedMatch = NUMBERED_LIST_REGEX.matchEntire(trimmed)
        when {
            isHorizontalRule(trimmed) -> {
                result += ChangelogBlock.Divider
            }
            trimmed.startsWith("#") -> {
                val hashes = trimmed.takeWhile { it == '#' }.length
                val level = hashes.coerceIn(1, 4)
                val title = trimmed.substring(hashes).trim()
                if (title.isNotEmpty()) result += ChangelogBlock.Heading(level = level, text = title)
            }
            trimmed.length >= 2 &&
                (trimmed[0] == '-' || trimmed[0] == '*' || trimmed[0] == '•') &&
                trimmed[1].isWhitespace() -> {
                val item = trimmed.substring(2).trim()
                if (item.isNotEmpty()) result += ChangelogBlock.Bullet(indentLevel = indentLevel, text = item)
            }
            numberedMatch != null -> {
                val number = numberedMatch.groupValues[1].toIntOrNull() ?: 1
                val item = numberedMatch.groupValues[2].trim()
                if (item.isNotEmpty()) {
                    result += ChangelogBlock.Numbered(indentLevel = indentLevel, number = number, text = item)
                }
            }
            else -> result += ChangelogBlock.Paragraph(trimmed)
        }
    }
    return result
}

/**
 * Parses inline `**bold**`, `` `code` ``, `[text](https://...)` links, and bare
 * `https://...` URLs into normalized spans without leaking raw Markdown delimiters.
 */
internal fun parseInlineMarkdown(text: String): List<ChangelogInlineSpan> {
    val spans = mutableListOf<ChangelogInlineSpan>()
    val plain = StringBuilder()

    fun flushPlain() {
        if (plain.isNotEmpty()) {
            spans += ChangelogInlineSpan.Text(plain.toString())
            plain.clear()
        }
    }

    var i = 0
    while (i < text.length) {
        // 1. Markdown link [label](url)
        if (text[i] == '[') {
            val closeBracket = text.indexOf(']', i + 1)
            if (closeBracket > i + 1 && closeBracket + 1 < text.length && text[closeBracket + 1] == '(') {
                var depth = 1
                var p = closeBracket + 2
                var closeParen = -1
                while (p < text.length) {
                    when (text[p]) {
                        '(' -> depth++
                        ')' -> {
                            depth--
                            if (depth == 0) {
                                closeParen = p
                                break
                            }
                        }
                    }
                    p++
                }
                if (closeParen > closeBracket + 2) {
                    val label = text.substring(i + 1, closeBracket)
                    val url = text.substring(closeBracket + 2, closeParen).trim()
                    if (isSafeMarkdownHttpsUrl(url)) {
                        flushPlain()
                        spans += ChangelogInlineSpan.Link(label = label, url = url)
                    } else {
                        // Non-HTTPS or unsafe targets render as plain text, never clickable.
                        plain.append(label)
                    }
                    i = closeParen + 1
                    continue
                }
            }
        }

        // 2. Bare https:// URL
        if (text.startsWith("https://", i, ignoreCase = true)) {
            var end = i
            while (end < text.length && !text[end].isWhitespace() &&
                text[end] !in charArrayOf('<', '>', '"', '\'', '[', ']')
            ) {
                end++
            }
            var candidate = text.substring(i, end)
            while (candidate.isNotEmpty()) {
                val last = candidate.last()
                val unbalancedParen = last == ')' &&
                    candidate.count { it == '(' } < candidate.count { it == ')' }
                if (last in TRAILING_URL_PUNCTUATION || unbalancedParen) {
                    candidate = candidate.dropLast(1)
                } else {
                    break
                }
            }
            if (isSafeMarkdownHttpsUrl(candidate)) {
                flushPlain()
                spans += ChangelogInlineSpan.Link(label = candidate, url = candidate)
                i += candidate.length
                continue
            }
        }

        // 3. Inline **bold**
        if (text.startsWith("**", i)) {
            val end = text.indexOf("**", i + 2)
            if (end > i + 2) {
                flushPlain()
                spans += ChangelogInlineSpan.Bold(text.substring(i + 2, end))
                i = end + 2
                continue
            }
        }

        // 4. Inline `code`
        if (text[i] == '`') {
            val end = text.indexOf('`', i + 1)
            if (end > i + 1) {
                flushPlain()
                spans += ChangelogInlineSpan.Code(text.substring(i + 1, end))
                i = end + 1
                continue
            }
        }

        plain.append(text[i])
        i++
    }
    flushPlain()
    return spans
}

/**
 * Renders inline `**bold**`, `` `code` ``, and `https://` links into an [AnnotatedString].
 */
@Composable
private fun renderInlineMarkdown(
    text: String,
    uriHandler: UriHandler,
): AnnotatedString {
    val boldColor = MaterialTheme.colorScheme.onSurface
    val codeBg = MaterialTheme.colorScheme.surface
    val linkColor = PhoneCamStudioTheme.colors.actionText
    val spans = parseInlineMarkdown(text)
    return buildAnnotatedString {
        for (span in spans) {
            when (span) {
                is ChangelogInlineSpan.Text -> append(span.text)
                is ChangelogInlineSpan.Bold -> {
                    withStyle(SpanStyle(fontWeight = FontWeight.SemiBold, color = boldColor)) {
                        append(span.text)
                    }
                }
                is ChangelogInlineSpan.Code -> {
                    withStyle(
                        SpanStyle(
                            fontFamily = FontFamily.Monospace,
                            color = boldColor,
                            background = codeBg,
                        ),
                    ) {
                        append(" ${span.text} ")
                    }
                }
                is ChangelogInlineSpan.Link -> {
                    withLink(
                        LinkAnnotation.Url(
                            url = span.url,
                            styles = TextLinkStyles(
                                style = SpanStyle(
                                    color = linkColor,
                                    fontWeight = FontWeight.Medium,
                                    textDecoration = TextDecoration.Underline,
                                ),
                            ),
                            linkInteractionListener = { link ->
                                if (link is LinkAnnotation.Url && isSafeMarkdownHttpsUrl(link.url)) {
                                    runCatching { uriHandler.openUri(link.url) }
                                }
                            },
                        ),
                    ) {
                        append(span.label)
                    }
                }
            }
        }
    }
}

@Composable
private fun ChangelogMarkdown(body: String) {
    val uriHandler = LocalUriHandler.current
    val blocks = parseChangelogBlocks(body)
    Column(verticalArrangement = Arrangement.spacedBy(5.dp)) {
        blocks.forEach { block ->
            when (block) {
                is ChangelogBlock.Divider -> {
                    Hairline(modifier = Modifier.padding(vertical = 3.dp))
                }
                is ChangelogBlock.Heading -> {
                    val headingStyle = when (block.level) {
                        1 -> MaterialTheme.typography.titleSmall.copy(fontWeight = FontWeight.Bold)
                        2 -> MaterialTheme.typography.labelLarge.copy(fontWeight = FontWeight.SemiBold)
                        3 -> MaterialTheme.typography.labelMedium.copy(fontWeight = FontWeight.SemiBold)
                        else -> MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.SemiBold)
                    }
                    val headingColor = if (block.level <= 3) {
                        MaterialTheme.colorScheme.onSurface
                    } else {
                        MaterialTheme.colorScheme.onSurfaceVariant
                    }
                    Text(
                        text = renderInlineMarkdown(block.text, uriHandler),
                        style = headingStyle,
                        color = headingColor,
                        modifier = Modifier.padding(top = if (block.level <= 2) 3.dp else 1.dp),
                    )
                }
                is ChangelogBlock.Bullet -> {
                    val bulletGlyph = if (block.indentLevel == 0) "•" else "◦"
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(start = (block.indentLevel * 12).dp),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                        verticalAlignment = Alignment.Top,
                    ) {
                        Text(
                            text = bulletGlyph,
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        Text(
                            text = renderInlineMarkdown(block.text, uriHandler),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            modifier = Modifier.weight(1f),
                        )
                    }
                }
                is ChangelogBlock.Numbered -> {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(start = (block.indentLevel * 12).dp),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                        verticalAlignment = Alignment.Top,
                    ) {
                        Text(
                            text = "${block.number}.",
                            style = MaterialTheme.typography.bodySmall.copy(fontFeatureSettings = "tnum"),
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        Text(
                            text = renderInlineMarkdown(block.text, uriHandler),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            modifier = Modifier.weight(1f),
                        )
                    }
                }
                is ChangelogBlock.Paragraph -> {
                    Text(
                        text = renderInlineMarkdown(block.text, uriHandler),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }
    }
}
