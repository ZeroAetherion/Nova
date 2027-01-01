package com.nova.echo

import android.content.pm.PackageManager
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.launch

// ── Shared building blocks ──────────────────────────────────────────────────
//
// Every control in both sheets is built from these four, so the palette is
// applied once rather than at forty call sites. Material's defaults are the
// wrong colours for this theme in a way that is very hard to fix piecemeal —
// one missed `colors =` argument and a purple thumb appears on a black sheet.

@Composable
private fun SheetTitle(text: String) {
    Text(text, style = MaterialTheme.typography.titleSmall, color = TextDim)
}

@Composable
private fun IonField(
    value: String,
    onValueChange: (String) -> Unit,
    label: String,
    numeric: Boolean = false,
    modifier: Modifier = Modifier,
) {
    OutlinedTextField(
        value = value,
        onValueChange = onValueChange,
        label = { Text(label, style = Telemetry) },
        singleLine = true,
        modifier = modifier.fillMaxWidth(),
        textStyle = TelemetryStrong.copy(fontSize = 13.sp, fontWeight = FontWeight.Normal),
        keyboardOptions = androidx.compose.foundation.text.KeyboardOptions(
            keyboardType = if (numeric) KeyboardType.Number else KeyboardType.Text,
        ),
        colors = OutlinedTextFieldDefaults.colors(
            focusedBorderColor = Ion,
            unfocusedBorderColor = Edge,
            focusedLabelColor = Ion,
            unfocusedLabelColor = TextDim,
            cursorColor = Ion,
            focusedTextColor = Text,
            unfocusedTextColor = Text,
            focusedContainerColor = Color.Transparent,
            unfocusedContainerColor = Color.Transparent,
        ),
    )
}

@Composable
private fun IonSwitch(label: String, sub: String?, checked: Boolean, onChange: (Boolean) -> Unit) {
    Row(
        Modifier.fillMaxWidth().padding(vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(label, color = Text, fontSize = 14.sp)
            sub?.let { Text(it, style = Telemetry) }
        }
        Switch(
            checked = checked,
            onCheckedChange = onChange,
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

/**
 * A selectable chip.
 *
 * Hand-rolled rather than `FilterChip`, whose border helper changed signature
 * between Material3 releases — this app pins a BOM, but a chip that stops
 * compiling on the next bump is a poor trade for a rounded rectangle with a
 * border on it.
 */
@Composable
private fun ChoiceChip(label: String, selected: Boolean, onClick: () -> Unit) {
    Box(
        Modifier
            .background(if (selected) Ion.copy(alpha = 0.12f) else Color.Transparent, RoundedCornerShape(4.dp))
            .border(1.dp, if (selected) Ion else Edge, RoundedCornerShape(4.dp))
            .clickable(onClick = onClick)
            .padding(horizontal = 12.dp, vertical = 7.dp)
    ) {
        Text(label, style = TelemetryStrong.copy(color = if (selected) Ion else TextDim, fontSize = 12.sp))
    }
}

@Composable
private fun SheetButton(label: String, accent: Color = Ion, enabled: Boolean = true, onClick: () -> Unit) {
    OutlinedButton(
        onClick = onClick,
        enabled = enabled,
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(4.dp),
        border = androidx.compose.foundation.BorderStroke(1.dp, if (enabled) accent.copy(alpha = 0.6f) else Edge),
        colors = ButtonDefaults.outlinedButtonColors(
            contentColor = accent,
            disabledContentColor = TextDim,
        ),
    ) {
        Text(label, style = TelemetryStrong.copy(color = if (enabled) accent else TextDim))
    }
}

// ── Global settings ─────────────────────────────────────────────────────────

/**
 * The gear icon.
 *
 * Everything here is global rather than per-host, which is the line that
 * decides what belongs in this sheet: a codec is a property of *this phone's
 * decoder*, an address is a property of *that machine*. Per-host settings live
 * behind a long press on the card instead.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SettingsSheet(
    settings: EchoSettings,
    controller: EchoController,
    micEnabled: Boolean,
    micActive: Boolean,
    micProblem: String?,
    onDismiss: () -> Unit,
) {
    val prefs = settings.prefsState
    val context = LocalContext.current

    // Asked for on first use rather than at launch: a microphone prompt before
    // the user has asked for a microphone is the kind of thing people decline
    // reflexively, and a declined permission is much harder to recover from
    // than an un-asked one.
    val micPermission = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { granted -> controller.onMicPermissionResult(granted) }

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        // Straight to full height. This activity is locked to landscape, where a
        // half-expanded sheet is a letterbox: three controls visible and the
        // rest behind a drag most people do not know is there.
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = Carbon,
        contentColor = Text,
        dragHandle = { BottomSheetDefaults.DragHandle(color = Edge) },
    ) {
        Column(
            Modifier
                .fillMaxWidth()
                .padding(horizontal = 20.dp)
                .padding(bottom = 28.dp)
                .verticalScroll(rememberScrollState()),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            Text("SETTINGS", style = MaterialTheme.typography.titleSmall, color = Ion)

            // ── Video ───────────────────────────────────────────────────────
            SheetTitle("VIDEO CODEC")
            EchoSettings.CODECS.forEach { (id, label, note) ->
                Row(
                    Modifier
                        .fillMaxWidth()
                        .selectable(
                            selected = prefs.codec == id,
                            onClick = { settings.edit { it.copy(codec = id) } },
                        )
                        .padding(vertical = 2.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    RadioButton(
                        selected = prefs.codec == id,
                        onClick = { settings.edit { it.copy(codec = id) } },
                        colors = RadioButtonDefaults.colors(selectedColor = Ion, unselectedColor = TextDim),
                    )
                    Column(Modifier.padding(start = 4.dp)) {
                        Text(label, color = if (prefs.codec == id) Ion else Text, fontSize = 14.sp)
                        Text(note, style = Telemetry)
                    }
                }
            }

            HorizontalDivider(color = Edge)

            SheetTitle("RESOLUTION")
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                EchoSettings.RESOLUTIONS.forEach { res ->
                    ChoiceChip(
                        label = res.substringAfter('x') + "P",
                        selected = prefs.resolution == res,
                        onClick = { settings.selectResolution(res) },
                    )
                }
            }

            SheetTitle("FRAMERATE")
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                EchoSettings.FRAMERATES.forEach { fps ->
                    ChoiceChip(
                        label = "${fps}FPS",
                        selected = prefs.fps == fps,
                        onClick = { settings.selectFps(fps) },
                    )
                }
            }

            SheetTitle("TARGET BITRATE")
            val recommended = EchoSettings.recommendedBitrateKbps(prefs.resolution, prefs.fps)
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                Text("${prefs.bitrateKbps / 1000} MBPS", style = TelemetryStrong.copy(fontSize = 20.sp, color = Ion))
                // Says whether this figure is the one the app chose or one the
                // user did. Without it, a snapped value and a deliberate
                // override look identical, and the next person to change the
                // resolution is surprised when "their" number moves.
                if (prefs.bitrateKbps != recommended) {
                    Badge("MANUAL // AUTO ${recommended / 1000}", Amber)
                } else {
                    Badge("AUTO", Matrix)
                }
            }
            Slider(
                value = (prefs.bitrateKbps / 1000).toFloat(),
                onValueChange = { settings.edit { p -> p.copy(bitrateKbps = it.toInt() * 1000) } },
                valueRange = EchoSettings.MIN_MBPS.toFloat()..EchoSettings.MAX_MBPS.toFloat(),
                // One stop per Mbps. Continuous would suggest a precision the
                // host does not honour anyway — it applies its own ceiling from
                // the negotiated resolution and framerate.
                steps = EchoSettings.MAX_MBPS - EchoSettings.MIN_MBPS - 1,
                colors = SliderDefaults.colors(
                    thumbColor = Ion,
                    activeTrackColor = Ion,
                    inactiveTrackColor = Edge,
                ),
            )
            Text(
                "Set automatically from the resolution and framerate, and re-set " +
                    "whenever either changes — drag to override. Still an opening bid: " +
                    "Nova caps it from what it actually negotiates, and the grant is " +
                    "what the decoder is configured from.",
                style = Telemetry,
            )

            SheetTitle("DYNAMIC RANGE")
            // Re-evaluated whenever the codec or mode changes, so the line
            // under the switch is a live answer for exactly what will be
            // requested — the same check `connect` makes before asking.
            val hdrRefusal = remember(prefs.codec, prefs.resolution, prefs.fps) {
                val (w, h) = prefs.resolution.split('x').let {
                    (it.getOrNull(0)?.toIntOrNull() ?: 1920) to (it.getOrNull(1)?.toIntOrNull() ?: 1080)
                }
                VideoPlayer.Support.hdr10Refusal(context, prefs.codec, w, h, prefs.fps)
            }
            IonSwitch(
                label = "HDR10",
                sub = when {
                    !prefs.hdr -> "Off — Nova sends Rec.709 SDR."
                    hdrRefusal == null -> "On — Nova sends HEVC Main10 in BT.2020 PQ and the " +
                        "screen switches to HDR while the stream is up."
                    else -> "On, but not used at this setting: $hdrRefusal. SDR is sent instead."
                },
                checked = prefs.hdr,
            ) { on -> settings.edit { it.copy(hdr = on) } }

            HorizontalDivider(color = Edge)

            // ── Audio ───────────────────────────────────────────────────────
            SheetTitle("AUDIO")
            IonSwitch(
                label = "Microphone passthrough",
                sub = when {
                    !micEnabled -> "The phone microphone becomes the PC microphone."
                    micActive -> "Capturing — the PC hears this phone."
                    else -> micProblem ?: "Starts with the next session."
                },
                // Read from the controller, which owns the microphone and
                // persists the intent itself. Mirroring it into two places is
                // how a switch ends up disagreeing with the thing it controls.
                checked = micEnabled,
            ) { wanted ->
                val granted = context.checkSelfPermission(android.Manifest.permission.RECORD_AUDIO) ==
                    PackageManager.PERMISSION_GRANTED
                when {
                    !wanted -> controller.setMicEnabled(false)
                    granted -> controller.setMicEnabled(true)
                    else -> {
                        // Intent recorded first, so capture starts by itself the
                        // moment the permission callback returns — otherwise the
                        // user has to flip the switch twice.
                        controller.setMicEnabled(true)
                        micPermission.launch(android.Manifest.permission.RECORD_AUDIO)
                    }
                }
            }

            HorizontalDivider(color = Edge)

            // ── Identity ────────────────────────────────────────────────────
            SheetTitle("THIS DEVICE")
            IonField(
                value = prefs.deviceName,
                onValueChange = { name -> settings.edit { it.copy(deviceName = name) } },
                label = "Name shown on the PC when pairing",
            )

            HorizontalDivider(color = Edge)

            // ── While streaming ─────────────────────────────────────────────
            SheetTitle("ON SCREEN")
            IonSwitch(
                label = "Clean UI",
                sub = "Hides the ☰ button over the stream. Swipe back to open " +
                    "the controls — the gesture works either way.",
                checked = prefs.cleanUi,
            ) { on -> settings.edit { it.copy(cleanUi = on) } }

            HorizontalDivider(color = Edge)

            SheetTitle("DIAGNOSTICS")
            IonSwitch(
                label = "Show raw fingerprints & hashes",
                sub = "64-character certificate hashes, relay URLs and the event log.",
                checked = prefs.showTelemetry,
            ) { on -> settings.edit { it.copy(showTelemetry = on) } }
        }
    }
}

// ── Per-host configuration ──────────────────────────────────────────────────

/**
 * The card's menu (hold, or ⋮): everything that is true of one machine.
 *
 * Sized to fit a phone in landscape without scrolling. Anything that needs more
 * room (an editor, diagnostics, the forget confirmation) replaces the menu rather
 * than growing below it, where it would open out of sight.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun HostSheet(
    host: KnownHost,
    presence: Presence,
    store: HostStore,
    controller: EchoController,
    showTelemetry: Boolean,
    /** A wake is in flight for this host. */
    waking: Boolean,
    onWake: () -> Unit,
    onConnect: () -> Unit,
    onDismiss: () -> Unit,
) {
    var panel by remember { mutableStateOf("") }

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        // Straight to full height: half-expanded in landscape is a letterbox.
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        // The default (640) wastes the width landscape has and height needs.
        sheetMaxWidth = 760.dp,
        containerColor = Carbon,
        contentColor = Text,
        dragHandle = {
            Box(
                Modifier
                    .padding(top = 8.dp, bottom = 6.dp)
                    .size(width = 32.dp, height = 3.dp)
                    .background(TextDim.copy(alpha = 0.5f), RoundedCornerShape(2.dp))
            )
        },
    ) {
        ScrollWithHint(Modifier.weight(1f, fill = false), key = panel) {
            HostHeader(host, presence)
            if (showTelemetry && host.fingerprint.isNotBlank()) {
                Text("FP ${host.fingerprint}", style = Telemetry, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
            HorizontalDivider(color = Edge)

            when (panel) {
                "endpoints" -> SheetPanel("EDIT ENDPOINTS", { panel = "" }) { EndpointEditor(host, store) }
                "rename" -> SheetPanel("RENAME HOST", { panel = "" }) { RenameEditor(host, store) }
                "diag" -> SheetPanel("DIAGNOSTICS // PING", { panel = "" }) { DiagnosticsPanel(host) }
                "forget" -> SheetPanel("FORGET PC", { panel = "" }) {
                    Text(
                        "Forgetting deletes the stored identity for this host. Pairing again " +
                            "means walking to the PC for a new PIN.",
                        style = Telemetry.copy(color = Amber),
                    )
                    ActionRow(
                        { m -> ActionButton("CANCEL", m, accent = TextDim) { panel = "" } },
                        { m ->
                            ActionButton("CONFIRM FORGET", m, accent = Crimson) {
                                store.forget(host.id)
                                onDismiss()
                            }
                        },
                    )
                }
                else -> {
                    LaunchModePicker(host, store)
                    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        ActionRow(
                            { m -> ActionButton("CONNECT", m, primary = true, enabled = host.streamable, onClick = onConnect) },
                            { m ->
                                ActionButton(
                                    if (waking) "WAKING… TAP TO RESEND" else "WAKE PC (LAN)", m,
                                    enabled = host.paired && !host.macAddress.isNullOrBlank(),
                                    onClick = onWake,
                                )
                            },
                        )
                        ActionRow(
                            { m -> ActionButton("EDIT ENDPOINTS", m) { panel = "endpoints" } },
                            { m -> ActionButton("RENAME HOST", m) { panel = "rename" } },
                        )
                        ActionRow(
                            { m -> ActionButton("DIAGNOSTICS // PING", m) { panel = "diag" } },
                            // A session outlives the app: a phone that was swiped away
                            // leaves Nova holding the display with no client left to
                            // give it back. This needs no session of our own.
                            { m ->
                                ActionButton("END SESSION", m, accent = Amber, enabled = host.streamable) {
                                    controller.releaseHostSession(host)
                                    onDismiss()
                                }
                            },
                        )
                    }
                    Row(
                        Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.Bottom,
                    ) {
                        HostInfo(host, Modifier.weight(1f))
                        ActionButton("FORGET PC", Modifier.width(112.dp), accent = Crimson, quiet = true) { panel = "forget" }
                    }
                    RelayWarning(host)
                }
            }
        }
    }
}

/** Name, state and last contact on one line. A long name gives way first. */
@Composable
private fun HostHeader(host: KnownHost, presence: Presence) {
    Row(
        Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Row(
            Modifier.weight(1f),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text(
                host.displayName, color = Text, fontSize = 17.sp, fontWeight = FontWeight.SemiBold,
                maxLines = 1, overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f, fill = false),
            )
            Badge(presence.label(), presence.accent())
        }
        Text("Last seen ${lastSeen(host.lastSeenMs)}", style = Telemetry, maxLines = 1)
    }
}

internal fun lastSeen(atMs: Long, nowMs: Long = System.currentTimeMillis()): String {
    if (atMs == 0L) return "never"
    val minutes = ((nowMs - atMs) / 60_000).coerceAtLeast(0)
    return when {
        minutes < 1 -> "just now"
        minutes < 60 -> "$minutes min ago"
        minutes < 48 * 60 -> "${minutes / 60} h ago"
        else -> "${minutes / (24 * 60)} days ago"
    }
}

/** One of the menu's sub-pages, with its way back. */
@Composable
private fun SheetPanel(title: String, onBack: () -> Unit, content: @Composable ColumnScope.() -> Unit) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        ActionButton("‹ BACK", Modifier.width(84.dp), accent = TextDim, onClick = onBack)
        SheetTitle(title)
    }
    Column(verticalArrangement = Arrangement.spacedBy(8.dp), content = content)
}

/** Two equal columns. */
@Composable
private fun ActionRow(left: @Composable (Modifier) -> Unit, right: @Composable (Modifier) -> Unit) {
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        left(Modifier.weight(1f))
        right(Modifier.weight(1f))
    }
}

/**
 * The menu's button: 38 dp, where Material's outlined button reserves 48.
 * [primary] is filled; [quiet] drops the tint for something rarely wanted.
 */
@Composable
internal fun ActionButton(
    label: String,
    modifier: Modifier = Modifier,
    accent: Color = Ion,
    primary: Boolean = false,
    quiet: Boolean = false,
    enabled: Boolean = true,
    onClick: () -> Unit,
) {
    val shape = RoundedCornerShape(4.dp)
    val ground = when {
        !enabled || quiet -> Color.Transparent
        primary -> accent
        else -> accent.copy(alpha = 0.06f)
    }
    Box(
        modifier
            .height(38.dp)
            .clip(shape)
            .background(ground)
            .border(1.dp, if (enabled) accent.copy(alpha = if (quiet) 0.4f else 0.55f) else Edge, shape)
            .clickable(enabled = enabled, role = Role.Button, onClick = onClick)
            .padding(horizontal = 8.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            label,
            style = TelemetryStrong.copy(
                color = when {
                    !enabled -> TextDim.copy(alpha = 0.6f)
                    primary -> Void
                    else -> accent
                },
            ),
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

/**
 * A scrolling column that says so: while there is more below, its bottom edge
 * fades out, and a thin bar shows the position. Neither is drawn when it all fits.
 */
@Composable
private fun ScrollWithHint(modifier: Modifier, key: Any, content: @Composable ColumnScope.() -> Unit) {
    val scroll = remember(key) { ScrollState(0) }
    Box(
        modifier.drawWithContent {
            drawContent()
            if (scroll.maxValue == 0 || scroll.maxValue == Int.MAX_VALUE) return@drawWithContent
            if (scroll.canScrollForward) {
                val fade = 36.dp.toPx()
                drawRect(
                    Brush.verticalGradient(listOf(Carbon.copy(alpha = 0f), Carbon), size.height - fade, size.height),
                    topLeft = Offset(0f, size.height - fade),
                    size = Size(size.width, fade),
                )
            }
            val bar = size.height * size.height / (size.height + scroll.maxValue)
            drawRoundRect(
                Ion.copy(alpha = 0.45f),
                topLeft = Offset(size.width - 7.dp.toPx(), (size.height - bar) * scroll.value / scroll.maxValue),
                size = Size(3.dp.toPx(), bar),
                cornerRadius = CornerRadius(2.dp.toPx()),
            )
        }
    ) {
        Column(
            Modifier
                .fillMaxWidth()
                .verticalScroll(scroll)
                .padding(start = 18.dp, end = 18.dp, bottom = 10.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
            content = content,
        )
    }
}

/** What a tap on the card opens into. Remembered per host. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun LaunchModePicker(host: KnownHost, store: HostStore) {
    Column(verticalArrangement = Arrangement.spacedBy(5.dp)) {
        FlowRow(
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            LaunchMode.entries.forEach { mode ->
                ChoiceChip(mode.label, selected = host.launchMode == mode) {
                    store.update(host.id) { it.copy(launchAppId = mode.appId) }
                }
            }
        }
        Text("Opens when you tap the card. Mirror shows the PC's own monitor.", style = Telemetry)
    }
}

/** The routes this phone holds for the host, in the order a tap tries them. */
@Composable
private fun HostInfo(host: KnownHost, modifier: Modifier = Modifier) {
    val relay = Probe.relayEndpoint(host.relayUrl)
    Column(
        modifier
            .background(Void, RoundedCornerShape(4.dp))
            .border(1.dp, Edge, RoundedCornerShape(4.dp))
            .padding(horizontal = 10.dp, vertical = 6.dp),
    ) {
        InfoLine("LAN", host.lanAddress?.let { "$it:${host.port}" })
        InfoLine("WAN / RELAY", relay?.let { "${it.first}:${it.second}" })
        host.wanEndpoint?.let { InfoLine("WAN MANUAL", it) }
        InfoLine("MAC", host.macAddress, unknown = "learned on the PC's own network")
    }
}

@Composable
private fun InfoLine(label: String, value: String?, unknown: String = "not known") {
    Row {
        Text(label, style = Telemetry, modifier = Modifier.width(96.dp), maxLines = 1)
        Text(
            value ?: unknown,
            style = if (value != null) Telemetry.copy(color = Text) else Telemetry,
            maxLines = 1, overflow = TextOverflow.Ellipsis,
        )
    }
}

/**
 * The URL is learned from the PC over mDNS, so a private one can only be replaced
 * at home. Saying so here beats a timeout on cellular.
 */
@Composable
private fun RelayWarning(host: KnownHost) {
    val relay = Probe.relayEndpoint(host.relayUrl) ?: return
    if (!isPrivateAddress(relay.first)) return
    Text(
        "That relay address only works at home. Open Echo on the home Wi-Fi while " +
            "the PC is on to pick up its public address.",
        style = Telemetry.copy(color = Amber),
    )
}

/** An IPv4 literal nobody outside the local network can dial. Names are not judged. */
internal fun isPrivateAddress(host: String): Boolean {
    val parts = host.split('.').map { it.toIntOrNull() ?: return false }
    if (parts.size != 4) return false
    val (a, b) = parts
    return a == 10 || a == 127 || (a == 172 && b in 16..31) || (a == 192 && b == 168) ||
        (a == 169 && b == 254) || (a == 100 && b in 64..127)
}

@Composable
private fun EndpointEditor(host: KnownHost, store: HostStore) {
    // Seeded from the host and keyed on its id, so switching cards reseeds and
    // an edit in progress is not carried onto a different machine.
    var address by remember(host.id) { mutableStateOf(host.lanAddress ?: "") }
    var port by remember(host.id) { mutableStateOf(host.port.toString()) }
    var wan by remember(host.id) { mutableStateOf(host.wanEndpoint ?: "") }
    var relay by remember(host.id) { mutableStateOf(host.relayUrl ?: "") }
    var pin by remember(host.id) { mutableStateOf(host.relayPin ?: "") }
    var saved by remember(host.id) { mutableStateOf(false) }

    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        IonField(address, { address = it; saved = false }, "Host IPv4 on the LAN")
        IonField(port, { port = it.filter(Char::isDigit); saved = false }, "Echo control port", numeric = true)
        IonField(wan, { wan = it; saved = false }, "WAN address or domain (optional)")
        IonField(relay, { relay = it; saved = false }, "Relay signalling URL")
        IonField(pin, { pin = it.trim(); saved = false }, "Relay certificate fingerprint")
        Text(
            "The relay pair is what makes a host reachable from outside this " +
                "network, and both halves are required — the fingerprint is what " +
                "authenticates the relay, so a URL without it cannot be dialled.",
            style = Telemetry,
        )
        SheetButton(if (saved) "SAVED" else "SAVE ENDPOINTS", accent = if (saved) Matrix else Ion) {
            store.update(host.id) {
                it.copy(
                    lanAddress = address.trim().takeIf(String::isNotBlank),
                    port = port.toIntOrNull() ?: KnownHost.DEFAULT_PORT,
                    wanEndpoint = wan.trim().takeIf(String::isNotBlank),
                    relayUrl = relay.trim().takeIf(String::isNotBlank),
                    relayPin = pin.trim().takeIf(String::isNotBlank),
                )
            }
            saved = true
        }
    }
}

@Composable
private fun RenameEditor(host: KnownHost, store: HostStore) {
    var alias by remember(host.id) { mutableStateOf(host.alias ?: "") }
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        IonField(alias, { alias = it }, "Alias — blank restores \"${host.name}\"")
        SheetButton("SAVE NAME") {
            store.update(host.id) { it.copy(alias = alias.trim().takeIf(String::isNotBlank)) }
        }
    }
}

@Composable
private fun DiagnosticsPanel(host: KnownHost) {
    val scope = rememberCoroutineScope()
    val filesDir = LocalContext.current.filesDir.absolutePath
    var lan by remember(host.id) { mutableStateOf<ProbeResult?>(null) }
    var relay by remember(host.id) { mutableStateOf<ProbeResult?>(null) }
    var registration by remember(host.id) { mutableStateOf<RelayStatus?>(null) }
    var running by remember(host.id) { mutableStateOf(false) }

    fun run() {
        if (running) return
        running = true
        scope.launch {
            lan = host.lanAddress?.let { Probe.tcp(it, host.port) }
            relay = Probe.relay(host.relayUrl)
            // Three questions, not two, and the third is the one that decides
            // whether tapping the card will work: the relay being up says
            // nothing about whether Nova is announcing to it.
            registration = Probe.hostRegistered(host, filesDir)
            running = false
        }
    }

    // Probed on open rather than on a button, because opening this panel IS the
    // question. The button is for asking again.
    LaunchedEffect(host.id) { run() }

    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        ProbeLine("LAN   ${host.lanAddress ?: "not set"}:${host.port}", lan, running)
        ProbeLine("RELAY " + (Probe.relayEndpoint(host.relayUrl)?.let { "${it.first}:${it.second}" } ?: "not set"), relay, running)
        Row(
            Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("HOST REGISTERED WITH RELAY", style = Telemetry, modifier = Modifier.weight(1f))
            when {
                registration == null && running -> Text("…", style = Telemetry.copy(color = Ion))
                registration == null -> Text("—", style = Telemetry)
                registration!!.registered -> Badge("YES", Matrix)
                else -> Badge("NO", Amber)
            }
        }
        registration?.takeIf { !it.registered && it.detail.isNotBlank() }?.let {
            Text(it.detail, style = Telemetry.copy(color = Amber))
        }
        registration?.candidates?.takeIf { it.isNotEmpty() }?.let {
            // The addresses the host is announcing. This is the answer to "do I
            // need to fill in a manual WAN endpoint?" — normally no, because
            // STUN discovers the public address and the host publishes it here
            // without anyone typing anything.
            Text("HOST CANDIDATES: ${it.joinToString(", ")}", style = Telemetry)
        }
        Text(
            "TCP connect time, not ICMP — Android gives an app no raw sockets. It " +
                "measures the path to the port, which is the question a card that " +
                "says OFFLINE is really asking.",
            style = Telemetry,
        )
        SheetButton(if (running) "PROBING…" else "PROBE AGAIN", enabled = !running) { run() }
    }
}

@Composable
private fun ProbeLine(label: String, result: ProbeResult?, running: Boolean) {
    Row(
        Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(label, style = Telemetry, modifier = Modifier.weight(1f))
        when {
            result == null && running -> Text("…", style = Telemetry.copy(color = Ion))
            result == null -> Text("—", style = Telemetry)
            result.reachable -> Badge("${result.millis} MS", if (result.millis <= 20) Matrix else Ion)
            else -> Badge("NO ANSWER", Crimson)
        }
    }
}

/** Add a host that mDNS cannot see — a different subnet, or a VPN. */
@Composable
fun AddHostDialog(onDismiss: () -> Unit, onAdd: (String, String, Int) -> Unit) {
    var name by remember { mutableStateOf("") }
    var address by remember { mutableStateOf("") }
    var port by remember { mutableStateOf(KnownHost.DEFAULT_PORT.toString()) }

    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = Carbon,
        titleContentColor = Ion,
        textContentColor = Text,
        title = { Text("ADD HOST", style = MaterialTheme.typography.titleSmall) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                IonField(name, { name = it }, "Name")
                IonField(address, { address = it }, "IPv4 address")
                IonField(port, { port = it.filter(Char::isDigit) }, "Port", numeric = true)
                Text(
                    "Pair over the LAN first; the relay can be filled in afterwards " +
                        "from the card.",
                    style = Telemetry,
                )
            }
        },
        confirmButton = {
            TextButton(
                onClick = { onAdd(name.trim(), address.trim(), port.toIntOrNull() ?: KnownHost.DEFAULT_PORT) },
                enabled = address.isNotBlank(),
            ) { Text("ADD", style = TelemetryStrong.copy(color = if (address.isNotBlank()) Ion else TextDim)) }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) { Text("CANCEL", style = TelemetryStrong.copy(color = TextDim)) }
        },
    )
}
