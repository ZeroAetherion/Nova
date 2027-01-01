package com.nova.echo

import android.graphics.RectF
import android.util.Log
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.scale
import androidx.compose.ui.layout.boundsInWindow
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import org.json.JSONObject

/**
 * What a finger on the picture does on the PC.
 *
 * One choice, because a finger can only mean one thing at a time. Capturing a
 * mouse is not in here: that is about a physical mouse, and someone can use both.
 */
enum class TouchMode(val label: String) { Off("OFF"), Pointer("POINTER"), Touch("TOUCH 1:1") }

/** Below this the two columns stack, which only split-screen reaches. */
private val TwoColumns = 500.dp

/**
 * The in-stream menu, and the ☰ button that opens it.
 *
 * The only way out of a live stream. It fits a landscape phone without
 * scrolling; it still can scroll, for a large font size or a split screen.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun BoxScope.StreamMenu(
    visible: Boolean,
    status: String,
    transport: String?,
    lastSource: String,
    captureEverHeld: Boolean,
    captureWhy: String,
    inputEnabled: Boolean,
    onInputEnabled: (Boolean) -> Unit,
    touchMode: TouchMode,
    onTouchMode: (TouchMode) -> Unit,
    captureMouse: Boolean,
    onCaptureMouse: (Boolean) -> Unit,
    micEnabled: Boolean,
    micActive: Boolean,
    micProblem: String?,
    onMicEnabled: (Boolean) -> Unit,
    syncEnabled: Boolean,
    videoDelayMs: Int,
    onSyncEnabled: (Boolean) -> Unit,
    cleanUi: Boolean,
    onCleanUi: (Boolean) -> Unit,
    onKeyboard: () -> Unit,
    onToggle: () -> Unit,
    /** Where the ☰ button is in the window; null once it is gone. */
    onMenuBounds: (RectF?) -> Unit,
    onStop: () -> Unit,
    stats: () -> String,
) {
    if (!visible) {
        // Clean UI: not drawn at all, so nothing over the video can swallow a
        // touch meant for the stream. The system back gesture still opens the menu.
        if (cleanUi) return
        DisposableEffect(Unit) { onDispose { onMenuBounds(null) } }
        TextButton(
            onClick = onToggle,
            modifier = Modifier.align(Alignment.TopEnd).onGloballyPositioned {
                val b = it.boundsInWindow()
                onMenuBounds(RectF(b.left, b.top, b.right, b.bottom))
            },
        ) {
            Text("☰", color = Ion.copy(alpha = 0.75f), fontSize = 22.sp)
        }
        return
    }

    // Separates "the host got my input late" from "I saw it late". The rest of the
    // pipeline's numbers go to logcat, once per opening.
    var roundTripMs by remember { mutableStateOf<Int?>(null) }
    LaunchedEffect(Unit) {
        Log.i("EchoMenu", "pipeline ${stats()}; capture $captureWhy; input $lastSource")
        while (true) {
            roundTripMs = runCatching { JSONObject(stats()).getInt("rtt_ms") }.getOrNull()
            kotlinx.coroutines.delay(500)
        }
    }

    Surface(
        modifier = Modifier
            .align(Alignment.TopCenter)
            .windowInsetsPadding(WindowInsets.systemBars.union(WindowInsets.displayCutout))
            .padding(10.dp)
            .widthIn(max = 760.dp),
        color = Carbon.copy(alpha = 0.95f),
        shape = RoundedCornerShape(8.dp),
        border = BorderStroke(1.dp, Edge),
    ) {
        BoxWithConstraints {
            val wide = maxWidth >= TwoColumns
            val roomy = maxWidth / LocalDensity.current.fontScale >= 620.dp
            Column(
                Modifier.verticalScroll(rememberScrollState()).padding(10.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                val info: @Composable RowScope.() -> Unit = {
                    Text(
                        streamLabel(status), style = TelemetryStrong, maxLines = 1,
                        overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f, fill = false),
                    )
                    // The route this session actually took: mid-stream is when a
                    // user asks why it feels the way it does.
                    transport?.let { Badge(transportPresence(it).label().substringAfter("// "), transportPresence(it).accent()) }
                    if (roomy || !wide) roundTripMs?.let { Text("$it ms", style = Telemetry, maxLines = 1) }
                }
                val actions: @Composable RowScope.(Modifier) -> Unit = { m ->
                    // Closes the menu on the way: the keyboard is wanted over the stream.
                    ActionButton("KEYBOARD", m) { onToggle(); onKeyboard() }
                    ActionButton("RESUME", m, onClick = onToggle)
                    ActionButton("STOP", m, accent = Crimson, primary = true, onClick = onStop)
                }
                if (wide) {
                    Row(
                        Modifier.fillMaxWidth().tile().padding(start = 12.dp, top = 6.dp, end = 6.dp, bottom = 6.dp),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Row(
                            Modifier.weight(1f),
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            content = info,
                        )
                        actions(Modifier.widthIn(min = if (roomy) 96.dp else 84.dp))
                    }
                } else {
                    Column(Modifier.tile().padding(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Row(
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            content = info,
                        )
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) { actions(Modifier.weight(1f)) }
                    }
                }

                val input: @Composable (Modifier) -> Unit = { m ->
                    MenuGroup("INPUT", m) {
                        MenuSwitch("Send input to PC", null, inputEnabled, onChange = onInputEnabled)
                        TouchModePicker(touchMode, inputEnabled, onTouchMode)
                        // Whether capture took, not whether it was asked for. It is
                        // always released while this menu is open, since a grabbed
                        // mouse cannot click it.
                        val waiting = captureMouse && !captureEverHeld
                        MenuSwitch(
                            "Game capture",
                            when {
                                !captureMouse -> "mouse stops at screen edges"
                                captureEverHeld -> "grabs the mouse on resume"
                                captureWhy.isEmpty() || captureWhy.startsWith("no mouse") -> "waiting for a mouse"
                                else -> captureWhy
                            },
                            captureMouse, enabled = inputEnabled, warn = waiting, onChange = onCaptureMouse,
                        )
                    }
                }
                val output: @Composable (Modifier) -> Unit = { m ->
                    MenuGroup("AUDIO & DISPLAY", m) {
                        MenuSwitch(
                            "Microphone → PC",
                            when {
                                !micEnabled -> "off"
                                micActive -> "live"
                                else -> micProblem ?: "starting…"
                            },
                            micEnabled, warn = micEnabled && !micActive, onChange = onMicEnabled,
                        )
                        // The trade, said on screen: audio has a floor set by the
                        // device, so sync holds the video back to meet it.
                        MenuSwitch(
                            "A/V sync",
                            when {
                                !syncEnabled -> "adds input lag"
                                videoDelayMs > 0 -> "adds input lag · video held $videoDelayMs ms"
                                else -> "adds input lag · measuring…"
                            },
                            syncEnabled, onChange = onSyncEnabled,
                        )
                        MenuSwitch("Clean UI", "hide ☰ button", cleanUi, onChange = onCleanUi)
                    }
                }
                if (wide) {
                    Row(Modifier.height(IntrinsicSize.Min), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        input(Modifier.weight(1f).fillMaxHeight())
                        output(Modifier.weight(1f).fillMaxHeight())
                    }
                } else {
                    input(Modifier.fillMaxWidth())
                    output(Modifier.fillMaxWidth())
                }

                // A gesture nobody knows about is a gesture nobody has; and the
                // device the last event came from says what moved when nobody did.
                val hint = "3-finger tap: keyboard · Swipe back: menu"
                val state = "capture ${if (!captureMouse) "off" else if (captureEverHeld) "ready" else "waiting"}" +
                    " · input ${if (inputEnabled) lastSource.substringAfter("last: ").replace("none", "idle") else "paused"}"
                // One line; two only when a large font or a split screen needs it.
                FlowRow(
                    Modifier.fillMaxWidth().tile().padding(horizontal = 12.dp, vertical = 5.dp),
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    val style = Telemetry.copy(letterSpacing = 0.sp)
                    Text("$hint  ", style = style)
                    Text(state, style = style)
                }
            }
        }
    }
}

/** "Streaming 1920x1080@60 hevc HDR10" as "1080p60 · HEVC HDR10"; anything else as it is. */
internal fun streamLabel(status: String): String {
    val m = Regex("""Streaming \d+x(\d+)@(\d+) (\w+)(.*)""").matchEntire(status) ?: return status
    val (height, fps, codec, rest) = m.destructured
    return "${height}p$fps · ${codec.uppercase()}$rest"
}

/** Opaque ground: at 95% a white desktop's text still shows behind the menu's own. */
private fun Modifier.tile() =
    background(Carbon, RoundedCornerShape(6.dp)).border(1.dp, Edge, RoundedCornerShape(6.dp))

@Composable
private fun MenuGroup(title: String, modifier: Modifier, content: @Composable ColumnScope.() -> Unit) {
    Column(
        modifier
            .tile()
            .padding(horizontal = 12.dp, vertical = 8.dp),
        verticalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        Text(title, style = Telemetry.copy(fontSize = 10.sp, letterSpacing = 1.5.sp))
        content()
    }
}

/** A switch whose whole row is the target: 44 dp, where Material's reserves 48 for the switch alone. */
@Composable
private fun MenuSwitch(
    label: String,
    sub: String?,
    checked: Boolean,
    enabled: Boolean = true,
    warn: Boolean = false,
    onChange: (Boolean) -> Unit,
) {
    Row(
        Modifier
            .fillMaxWidth()
            .heightIn(min = 44.dp)
            .toggleable(checked, enabled = enabled, role = Role.Switch, onValueChange = onChange),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Column(Modifier.weight(1f)) {
            Text(label, color = if (enabled) Text else TextDim, fontSize = 13.sp, lineHeight = 17.sp)
            sub?.let {
                Text(
                    it, style = Telemetry.copy(color = if (warn && enabled) Amber else TextDim, lineHeight = 14.sp),
                    maxLines = 3, overflow = TextOverflow.Ellipsis,
                )
            }
        }
        Switch(
            checked = checked,
            onCheckedChange = null,
            enabled = enabled,
            modifier = Modifier.scale(0.78f),
            colors = SwitchDefaults.colors(
                checkedThumbColor = Void,
                checkedTrackColor = Ion,
                checkedBorderColor = Ion,
                uncheckedThumbColor = TextDim,
                uncheckedTrackColor = Carbon,
                uncheckedBorderColor = Edge,
            ),
        )
    }
}

@Composable
private fun TouchModePicker(mode: TouchMode, enabled: Boolean, onMode: (TouchMode) -> Unit) {
    val shape = RoundedCornerShape(4.dp)
    Row(
        Modifier.fillMaxWidth().heightIn(min = 44.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text("Touch", color = if (enabled) Text else TextDim, fontSize = 13.sp)
        Row(
            Modifier.weight(1f).height(36.dp).clip(shape).border(1.dp, Edge, shape).selectableGroup(),
        ) {
            for (m in TouchMode.entries) {
                val on = m == mode
                val accent = if (enabled) Ion else TextDim
                Box(
                    Modifier
                        .weight(m.label.length + 2f)
                        .fillMaxHeight()
                        .then(
                            if (on) Modifier.background(accent.copy(alpha = 0.14f), shape)
                                .border(1.dp, accent.copy(alpha = 0.7f), shape)
                            else Modifier
                        )
                        .selectable(on, enabled = enabled, role = Role.RadioButton) { onMode(m) },
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        m.label,
                        style = TelemetryStrong.copy(color = if (on) accent else TextDim, fontSize = 11.sp, letterSpacing = 0.sp),
                        maxLines = 1, softWrap = false,
                    )
                }
            }
        }
    }
}
