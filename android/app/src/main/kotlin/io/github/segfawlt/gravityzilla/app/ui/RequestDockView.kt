// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.ui.OpenCodeIcon
import io.github.segfawlt.gravityzilla.ui.OpenCodeIconSize
import io.github.segfawlt.gravityzilla.ui.OpenCodePrimaryButton
import io.github.segfawlt.gravityzilla.ui.OpenCodeRadius
import io.github.segfawlt.gravityzilla.ui.OpenCodeSecondaryButton
import io.github.segfawlt.gravityzilla.ui.OpenCodeSwitch
import io.github.segfawlt.gravityzilla.ui.OpenCodeTextField
import io.github.segfawlt.gravityzilla.ui.OpenCodeTextStyles
import io.github.segfawlt.gravityzilla.ui.OpenCodeTheme
import io.github.segfawlt.gravityzilla.ui.SFSymbol
import io.github.segfawlt.gravityzilla.ui.openCodeHairline
import io.github.segfawlt.gravityzilla.ui.openCodeTapTarget
import io.github.segfawlt.gravityzilla.wire.DialogRequest
import io.github.segfawlt.gravityzilla.wire.ElicitField
import io.github.segfawlt.gravityzilla.wire.ElicitFieldKind
import io.github.segfawlt.gravityzilla.wire.ElicitationReplyAction
import io.github.segfawlt.gravityzilla.wire.ElicitationRequest
import io.github.segfawlt.gravityzilla.wire.ToastRecord
import io.github.segfawlt.gravityzilla.wire.ToastSeverity
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonPrimitive

@Composable
fun RequestDockView(
    slice: OpenCodeRequestDockSlice,
    onReplyDialog: (requestId: String, choice: String) -> Unit,
    onReplyElicitation: (requestId: String, action: ElicitationReplyAction, values: Map<String, JsonElement>) -> Unit,
    onToastAction: (toastId: String, actionId: String, undoToken: String?) -> Unit,
    modifier: Modifier = Modifier,
) {
    if (!slice.hasAny) return

    Column(
        modifier = modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        slice.pendingDialogs.forEach { dialog ->
            DialogDockCard(dialog = dialog, onReply = { choice -> onReplyDialog(dialog.requestId, choice) })
        }
        slice.pendingElicitations.forEach { elicit ->
            ElicitationDockCard(
                elicitation = elicit,
                onReply = { action, values -> onReplyElicitation(elicit.requestId, action, values) },
            )
        }
        slice.activeToasts.take(3).forEach { toast ->
            ToastDockCard(toast = toast, onAction = onToastAction)
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun DialogDockCard(
    dialog: DialogRequest,
    onReply: (String) -> Unit,
) {
    val colors = OpenCodeTheme.colors
    val shape = RoundedCornerShape(OpenCodeRadius.card)
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(colors.groupedCard)
            .openCodeHairline(shape)
            .padding(12.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            OpenCodeIcon(
                symbol = SFSymbol.CheckmarkSeal,
                contentDescription = null,
                size = OpenCodeIconSize.Small.dp,
                tint = colors.accent,
            )
            Text(
                text = dialog.title,
                style = OpenCodeTextStyles.headline,
                color = colors.text,
            )
        }
        if (dialog.prompt.isNotBlank()) {
            Text(
                text = dialog.prompt,
                style = OpenCodeTextStyles.footnote,
                color = colors.secondaryText,
            )
        }
        FlowRow(
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            dialog.options.forEachIndexed { idx, opt ->
                if (idx == 0) {
                    OpenCodePrimaryButton(onClick = { onReply(opt) }) { Text(opt) }
                } else {
                    OpenCodeSecondaryButton(onClick = { onReply(opt) }) { Text(opt) }
                }
            }
        }
    }
}

@Composable
private fun ElicitationDockCard(
    elicitation: ElicitationRequest,
    onReply: (ElicitationReplyAction, Map<String, JsonElement>) -> Unit,
) {
    val colors = OpenCodeTheme.colors
    val shape = RoundedCornerShape(OpenCodeRadius.card)
    val textValues = remember(elicitation.requestId) { mutableStateMapOf<String, String>() }
    val boolValues = remember(elicitation.requestId) { mutableStateMapOf<String, Boolean>() }
    val enumValues = remember(elicitation.requestId) { mutableStateMapOf<String, Set<String>>() }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(colors.groupedCard)
            .openCodeHairline(shape)
            .padding(12.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Text(
            text = elicitation.title,
            style = OpenCodeTextStyles.headline,
            color = colors.text,
        )
        if (elicitation.message.isNotBlank()) {
            Text(
                text = elicitation.message,
                style = OpenCodeTextStyles.footnote,
                color = colors.secondaryText,
            )
        }

        elicitation.fields.forEach { field ->
            ElicitFieldInput(
                field = field,
                textValue = textValues[field.name].orEmpty(),
                onTextChange = { textValues[field.name] = it },
                boolValue = boolValues[field.name] ?: false,
                onBoolChange = { boolValues[field.name] = it },
                selectedOptions = enumValues[field.name].orEmpty(),
                onOptionsChange = { enumValues[field.name] = it },
            )
        }

        Row(
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            OpenCodePrimaryButton(
                onClick = {
                    val payload = buildMap<String, JsonElement> {
                        elicitation.fields.forEach { field ->
                            when (val kind = field.kind) {
                                is ElicitFieldKind.Text -> {
                                    textValues[field.name]?.let { put(field.name, JsonPrimitive(it)) }
                                }
                                ElicitFieldKind.Number -> {
                                    textValues[field.name]?.toDoubleOrNull()?.let { put(field.name, JsonPrimitive(it)) }
                                }
                                ElicitFieldKind.BooleanKind -> {
                                    put(field.name, JsonPrimitive(boolValues[field.name] ?: false))
                                }
                                is ElicitFieldKind.EnumKind -> {
                                    val chosen = enumValues[field.name].orEmpty()
                                    if (kind.multi) {
                                        put(field.name, JsonArray(chosen.map(::JsonPrimitive)))
                                    } else {
                                        chosen.firstOrNull()?.let { put(field.name, JsonPrimitive(it)) }
                                    }
                                }
                            }
                        }
                    }
                    onReply(ElicitationReplyAction.ACCEPT, payload)
                },
            ) { Text("Submit") }
            OpenCodeSecondaryButton(onClick = { onReply(ElicitationReplyAction.DECLINE, emptyMap()) }) { Text("Decline") }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun ElicitFieldInput(
    field: ElicitField,
    textValue: String,
    onTextChange: (String) -> Unit,
    boolValue: Boolean,
    onBoolChange: (Boolean) -> Unit,
    selectedOptions: Set<String>,
    onOptionsChange: (Set<String>) -> Unit,
) {
    val colors = OpenCodeTheme.colors
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text(
            text = if (field.required) "${field.label} *" else field.label,
            style = OpenCodeTextStyles.caption1,
            color = colors.text,
        )
        when (val kind = field.kind) {
            is ElicitFieldKind.Text -> OpenCodeTextField(
                value = textValue,
                onValueChange = onTextChange,
                placeholder = field.label,
                modifier = Modifier.fillMaxWidth(),
            )
            ElicitFieldKind.Number -> OpenCodeTextField(
                value = textValue,
                onValueChange = onTextChange,
                placeholder = "0",
                modifier = Modifier.fillMaxWidth(),
            )
            ElicitFieldKind.BooleanKind -> Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                OpenCodeSwitch(checked = boolValue, onCheckedChange = onBoolChange)
                Text(
                    text = if (boolValue) "Yes" else "No",
                    style = OpenCodeTextStyles.footnote,
                    color = colors.secondaryText,
                )
            }
            is ElicitFieldKind.EnumKind -> FlowRow(
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                kind.options.forEach { opt ->
                    val selected = opt in selectedOptions
                    val chipShape = RoundedCornerShape(OpenCodeRadius.control)
                    Text(
                        text = opt,
                        style = OpenCodeTextStyles.caption2,
                        color = if (selected) colors.accent else colors.text,
                        modifier = Modifier
                            .clip(chipShape)
                            .background(if (selected) colors.accent.copy(alpha = 0.16f) else colors.codeBand)
                            .openCodeHairline(chipShape)
                            .clickable {
                                val next = if (kind.multi) {
                                    if (selected) selectedOptions - opt else selectedOptions + opt
                                } else {
                                    setOf(opt)
                                }
                                onOptionsChange(next)
                            }
                            .padding(horizontal = 10.dp, vertical = 6.dp),
                    )
                }
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun ToastDockCard(
    toast: ToastRecord,
    onAction: (toastId: String, actionId: String, undoToken: String?) -> Unit,
) {
    val colors = OpenCodeTheme.colors
    val shape = RoundedCornerShape(OpenCodeRadius.card)
    val accentColor = when (toast.severity) {
        ToastSeverity.ERROR -> colors.destructive
        ToastSeverity.WARNING -> colors.warning
        ToastSeverity.SUCCESS -> colors.diffAddedText
        ToastSeverity.INFO -> colors.accent
        ToastSeverity.ACTION_REQUIRED -> colors.warning
    }
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(colors.groupedCard)
            .openCodeHairline(shape)
            .padding(12.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(
                text = toast.title,
                style = OpenCodeTextStyles.caption1,
                color = accentColor,
                modifier = Modifier.weight(1f),
            )
            Box(
                modifier = Modifier
                    .openCodeTapTarget()
                    .clip(CircleShape)
                    .semantics { role = Role.Button }
                    .clickable { onAction(toast.id, "dismiss", null) },
                contentAlignment = Alignment.Center,
            ) {
                OpenCodeIcon(
                    symbol = SFSymbol.Xmark,
                    contentDescription = "Dismiss notification",
                    size = OpenCodeIconSize.Small.dp,
                    tint = colors.secondaryText,
                )
            }
        }
        if (toast.body.isNotBlank()) {
            Text(
                text = toast.body,
                style = OpenCodeTextStyles.footnote,
                color = colors.secondaryText,
            )
        }
        if (toast.actions.isNotEmpty()) {
            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                toast.actions.forEach { act ->
                    OpenCodeSecondaryButton(onClick = { onAction(toast.id, act.id, act.undoToken) }) { Text(act.label) }
                }
            }
        }
    }
}
