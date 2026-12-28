package io.github.segfawlt.gravityzilla.app.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.OpenInNew
import androidx.compose.material3.Button
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.app.theme.LocalDuxColors
import io.github.segfawlt.gravityzilla.wire.DialogRequest
import io.github.segfawlt.gravityzilla.wire.ElicitField
import io.github.segfawlt.gravityzilla.wire.ElicitFieldKind
import io.github.segfawlt.gravityzilla.wire.ElicitationReplyAction
import io.github.segfawlt.gravityzilla.wire.ElicitationRequest
import io.github.segfawlt.gravityzilla.wire.SessionId
import io.github.segfawlt.gravityzilla.wire.ToastRecord
import io.github.segfawlt.gravityzilla.wire.ToastSeverity
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonPrimitive

@Composable
fun ApprovalOverlayColumn(
    viewedSessionId: SessionId?,
    dialogs: List<DialogRequest>,
    elicitations: List<ElicitationRequest>,
    toasts: List<ToastRecord>,
    onSelectSession: (SessionId) -> Unit,
    onReplyDialog: (String, String) -> Unit,
    onReplyElicitation: (String, ElicitationReplyAction, Map<String, JsonElement>) -> Unit,
    onToastAction: (String, String, String?) -> Unit,
    modifier: Modifier = Modifier,
) {
    val viewedRaw = viewedSessionId?.value
    val visibleDialogs = remember(dialogs, viewedRaw) {
        dialogs.sortedByDescending { it.sessionId == viewedRaw }
    }
    val visibleElicitations = remember(elicitations, viewedRaw) {
        elicitations.sortedByDescending { it.sessionId == viewedRaw }
    }
    val visibleToasts = remember(toasts, viewedRaw) {
        toasts.filter { toast ->
            !toast.resolved && (
                toast.actions.isNotEmpty() ||
                    toast.severity == ToastSeverity.ACTION_REQUIRED ||
                    toast.severity == ToastSeverity.ERROR
                ) && (toast.sessionId == null || toast.sessionId == viewedRaw)
        }
    }

    if (visibleDialogs.isEmpty() && visibleElicitations.isEmpty() && visibleToasts.isEmpty()) {
        return
    }

    Column(
        modifier = modifier
            .fillMaxWidth()
            .heightIn(max = 300.dp)
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 12.dp, vertical = 6.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        for (dialog in visibleDialogs) {
            DialogApprovalCard(
                dialog = dialog,
                isOtherSession = viewedRaw != null && dialog.sessionId != viewedRaw && dialog.sessionId.isNotBlank(),
                onJumpSession = { onSelectSession(SessionId(dialog.sessionId)) },
                onChoose = { choice -> onReplyDialog(dialog.requestId, choice) },
            )
        }
        for (elicitation in visibleElicitations) {
            ElicitationApprovalCard(
                elicitation = elicitation,
                isOtherSession = viewedRaw != null &&
                    elicitation.sessionId != viewedRaw &&
                    elicitation.sessionId.isNotBlank(),
                onJumpSession = { onSelectSession(SessionId(elicitation.sessionId)) },
                onReply = { action, values ->
                    onReplyElicitation(elicitation.requestId, action, values)
                },
            )
        }
        for (toast in visibleToasts) {
            ActionToastBanner(
                toast = toast,
                onAction = { actionId, undoToken ->
                    onToastAction(toast.id, actionId, undoToken)
                },
            )
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun DialogApprovalCard(
    dialog: DialogRequest,
    isOtherSession: Boolean,
    onJumpSession: () -> Unit,
    onChoose: (String) -> Unit,
) {
    val dux = LocalDuxColors.current
    Surface(
        modifier = Modifier.fillMaxWidth(),
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        shape = MaterialTheme.shapes.medium,
        border = BorderStroke(1.dp, dux.alertAmber),
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = dialog.title.ifBlank { "Decision required" },
                    style = MaterialTheme.typography.titleSmall,
                    color = dux.alertAmber,
                    fontWeight = FontWeight.SemiBold,
                    modifier = Modifier.weight(1f),
                )
                if (isOtherSession) {
                    TextButton(onClick = onJumpSession) {
                        Text("Open session")
                    }
                }
            }
            if (dialog.prompt.isNotBlank()) {
                Text(
                    text = dialog.prompt,
                    style = MaterialTheme.typography.bodyMedium,
                )
            }
            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                dialog.options.forEachIndexed { idx, opt ->
                    if (idx == 0) {
                        Button(onClick = { onChoose(opt) }) {
                            Text(opt)
                        }
                    } else {
                        FilledTonalButton(onClick = { onChoose(opt) }) {
                            Text(opt)
                        }
                    }
                }
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun ElicitationApprovalCard(
    elicitation: ElicitationRequest,
    isOtherSession: Boolean,
    onJumpSession: () -> Unit,
    onReply: (ElicitationReplyAction, Map<String, JsonElement>) -> Unit,
) {
    val dux = LocalDuxColors.current
    val uriHandler = LocalUriHandler.current
    val textValues = remember(elicitation.requestId) { mutableStateMapOf<String, String>() }
    val boolValues = remember(elicitation.requestId) { mutableStateMapOf<String, Boolean>() }
    val multiEnumValues = remember(elicitation.requestId) { mutableStateMapOf<String, Set<String>>() }

    val formValid = remember(
        elicitation.fields,
        textValues.toMap(),
        boolValues.toMap(),
        multiEnumValues.toMap(),
    ) {
        elicitation.fields.all { field ->
            isElicitFieldValid(
                field = field,
                textMap = textValues,
                multiMap = multiEnumValues,
            )
        }
    }

    Surface(
        modifier = Modifier.fillMaxWidth(),
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        shape = MaterialTheme.shapes.medium,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.primary),
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = elicitation.title.ifBlank { "Input requested" },
                    style = MaterialTheme.typography.titleSmall,
                    color = MaterialTheme.colorScheme.primary,
                    fontWeight = FontWeight.SemiBold,
                    modifier = Modifier.weight(1f),
                )
                if (isOtherSession) {
                    TextButton(onClick = onJumpSession) {
                        Text("Open session")
                    }
                }
            }

            if (elicitation.message.isNotBlank()) {
                Text(
                    text = elicitation.message,
                    style = MaterialTheme.typography.bodyMedium,
                )
            }

            val targetUrl = elicitation.url?.takeIf { it.isNotBlank() }
            if (targetUrl != null) {
                OutlinedButton(
                    onClick = { runCatching { uriHandler.openUri(targetUrl) } },
                ) {
                    Icon(
                        imageVector = Icons.AutoMirrored.Filled.OpenInNew,
                        contentDescription = null,
                        modifier = Modifier.size(16.dp),
                    )
                    Spacer(Modifier.width(6.dp))
                    Text("Open authorization link")
                }
            }

            for (field in elicitation.fields) {
                when (val kind = field.kind) {
                    is ElicitFieldKind.Text -> {
                        val current = textValues[field.name].orEmpty()
                        OutlinedTextField(
                            value = current,
                            onValueChange = { next ->
                                val clipped = if (kind.maxLen != null && next.length > kind.maxLen!!) {
                                    next.take(kind.maxLen!!)
                                } else {
                                    next
                                }
                                textValues[field.name] = clipped
                            },
                            modifier = Modifier.fillMaxWidth(),
                            singleLine = true,
                            label = {
                                Text(if (field.required) "${field.label} *" else field.label)
                            },
                            isError = current.isNotEmpty() &&
                                kind.pattern != null &&
                                runCatching { !Regex(kind.pattern!!).matches(current) }.getOrDefault(false),
                        )
                    }

                    ElicitFieldKind.Number -> {
                        val current = textValues[field.name].orEmpty()
                        OutlinedTextField(
                            value = current,
                            onValueChange = { textValues[field.name] = it },
                            modifier = Modifier.fillMaxWidth(),
                            singleLine = true,
                            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Decimal),
                            label = {
                                Text(if (field.required) "${field.label} *" else field.label)
                            },
                            isError = current.isNotEmpty() && current.toDoubleOrNull() == null,
                        )
                    }

                    ElicitFieldKind.BooleanKind -> {
                        val checked = boolValues[field.name] ?: false
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(text = field.label, style = MaterialTheme.typography.bodyMedium)
                            Switch(
                                checked = checked,
                                onCheckedChange = { boolValues[field.name] = it },
                            )
                        }
                    }

                    is ElicitFieldKind.EnumKind -> {
                        Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            Text(
                                text = if (field.required) "${field.label} *" else field.label,
                                style = MaterialTheme.typography.labelMedium,
                                color = dux.alertAmber.takeIf { field.required } ?: MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                for (opt in kind.options) {
                                    val selected = if (kind.multi) {
                                        multiEnumValues[field.name].orEmpty().contains(opt)
                                    } else {
                                        textValues[field.name] == opt
                                    }
                                    FilterChip(
                                        selected = selected,
                                        onClick = {
                                            if (kind.multi) {
                                                val prev = multiEnumValues[field.name].orEmpty()
                                                multiEnumValues[field.name] =
                                                    if (selected) prev - opt else prev + opt
                                            } else {
                                                textValues[field.name] = opt
                                            }
                                        },
                                        label = { Text(opt) },
                                    )
                                }
                            }
                        }
                    }
                }
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Button(
                    enabled = formValid,
                    onClick = {
                        val payload = buildElicitationValues(
                            fields = elicitation.fields,
                            textMap = textValues,
                            boolMap = boolValues,
                            multiMap = multiEnumValues,
                        )
                        onReply(ElicitationReplyAction.ACCEPT, payload)
                    },
                ) {
                    Text("Submit")
                }
                FilledTonalButton(
                    onClick = { onReply(ElicitationReplyAction.DECLINE, emptyMap()) },
                ) {
                    Text("Decline")
                }
                TextButton(
                    onClick = { onReply(ElicitationReplyAction.CANCEL, emptyMap()) },
                ) {
                    Text("Cancel")
                }
            }
        }
    }
}

private fun isElicitFieldValid(
    field: ElicitField,
    textMap: Map<String, String>,
    multiMap: Map<String, Set<String>>,
): Boolean = when (val kind = field.kind) {
    is ElicitFieldKind.Text -> {
        val v = textMap[field.name].orEmpty()
        if (field.required && v.isBlank()) {
            false
        } else if (v.isNotEmpty() && kind.maxLen != null && v.length > kind.maxLen!!) {
            false
        } else if (v.isNotEmpty() && kind.pattern != null) {
            runCatching { Regex(kind.pattern!!).matches(v) }.getOrDefault(true)
        } else {
            true
        }
    }
    ElicitFieldKind.Number -> {
        val v = textMap[field.name].orEmpty().trim()
        if (field.required && v.isEmpty()) {
            false
        } else {
            v.isEmpty() || v.toDoubleOrNull() != null
        }
    }
    ElicitFieldKind.BooleanKind -> true
    is ElicitFieldKind.EnumKind -> {
        if (kind.multi) {
            !field.required || multiMap[field.name].orEmpty().isNotEmpty()
        } else {
            !field.required || !textMap[field.name].isNullOrBlank()
        }
    }
}

private fun buildElicitationValues(
    fields: List<ElicitField>,
    textMap: Map<String, String>,
    boolMap: Map<String, Boolean>,
    multiMap: Map<String, Set<String>>,
): Map<String, JsonElement> = buildMap {
    for (field in fields) {
        when (val kind = field.kind) {
            is ElicitFieldKind.Text -> {
                textMap[field.name]?.takeIf { it.isNotEmpty() }?.let {
                    put(field.name, JsonPrimitive(it))
                }
            }
            ElicitFieldKind.Number -> {
                val raw = textMap[field.name]?.trim().orEmpty()
                val asLong = raw.toLongOrNull()
                val asDouble = raw.toDoubleOrNull()
                if (asLong != null) {
                    put(field.name, JsonPrimitive(asLong))
                } else if (asDouble != null) {
                    put(field.name, JsonPrimitive(asDouble))
                }
            }
            ElicitFieldKind.BooleanKind -> {
                put(field.name, JsonPrimitive(boolMap[field.name] ?: false))
            }
            is ElicitFieldKind.EnumKind -> {
                if (kind.multi) {
                    val selected = multiMap[field.name].orEmpty().toList()
                    put(field.name, JsonArray(selected.map(::JsonPrimitive)))
                } else {
                    textMap[field.name]?.takeIf { it.isNotEmpty() }?.let {
                        put(field.name, JsonPrimitive(it))
                    }
                }
            }
        }
    }
}

@Composable
private fun ActionToastBanner(
    toast: ToastRecord,
    onAction: (String, String?) -> Unit,
) {
    val dux = LocalDuxColors.current
    val borderColor = when (toast.severity) {
        ToastSeverity.ERROR -> dux.alertRed
        ToastSeverity.WARNING,
        ToastSeverity.ACTION_REQUIRED -> dux.alertAmber
        ToastSeverity.SUCCESS -> dux.alertGreen
        ToastSeverity.INFO -> MaterialTheme.colorScheme.outline
    }

    Surface(
        modifier = Modifier.fillMaxWidth(),
        color = MaterialTheme.colorScheme.surfaceContainer,
        shape = MaterialTheme.shapes.small,
        border = BorderStroke(1.dp, borderColor),
    ) {
        Column(
            modifier = Modifier.padding(10.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = buildString {
                        append(toast.title)
                        if (toast.repeatCount > 1) append(" (x${toast.repeatCount})")
                    },
                    style = MaterialTheme.typography.labelLarge,
                    fontWeight = FontWeight.SemiBold,
                )
            }
            if (toast.body.isNotBlank()) {
                Text(
                    text = toast.body,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            toast.progressPct?.let { pct ->
                LinearProgressIndicator(
                    progress = { (pct.coerceIn(0, 100)) / 100f },
                    modifier = Modifier.fillMaxWidth(),
                )
            }
            if (toast.actions.isNotEmpty()) {
                Row(
                    modifier = Modifier.horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    for (act in toast.actions) {
                        FilledTonalButton(
                            onClick = { onAction(act.id, act.undoToken) },
                        ) {
                            Text(act.label)
                        }
                    }
                }
            }
        }
    }
}
