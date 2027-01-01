package com.nova.echo

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.indication
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.PressInteraction
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.onLongClick
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * Where a host is answering from *right now*.
 *
 * Deliberately three states rather than a boolean, because "offline" was doing
 * two jobs and neither well. A host that is not on this Wi-Fi may still be one
 * relay hop away and perfectly streamable; a host with no relay at all is not.
 * The badge says which, so tapping a card is never a guess.
 */
enum class Presence {
    Lan,
    Wan,
    /** The manually configured WAN endpoint is the one carrying media. */
    DirectWan,
    /**
     * Not on this network, but the relay says the host is announcing right now
     * — so tapping will reach it over the internet.
     *
     * The state that fixes the misleading badge: a host on the far side of a
     * relay was reading OFFLINE, which told the user not to bother with a
     * machine that was perfectly reachable.
     */
    RelayReady,
    Cached,
}

fun Presence.label() = when (this) {
    Presence.Lan -> "ONLINE // LAN"
    Presence.Wan -> "ONLINE // WAN_PUNCH"
    Presence.DirectWan -> "ONLINE // DIRECT_WAN"
    Presence.RelayReady -> "ONLINE // RELAY_READY"
    Presence.Cached -> "OFFLINE // CACHED"
}

fun Presence.accent() = when (this) {
    // Green is reserved for "the network answered on the local segment", which
    // is the only case where latency is not at the mercy of the internet.
    Presence.Lan -> Matrix
    Presence.Wan, Presence.DirectWan, Presence.RelayReady -> Ion
    Presence.Cached -> TextDim
}

/**
 * The transport the engine reported, as a badge state.
 *
 * The string comes from `session::Transport::as_str` on the Rust side and is
 * API between the two. An unrecognised value falls back to [Presence.Wan]
 * rather than to `Cached`: whatever it is, a path is open, and a card reading
 * OFFLINE beside a live picture is the one answer that is certainly wrong.
 */
fun transportPresence(transport: String): Presence = when (transport) {
    "lan" -> Presence.Lan
    "direct_wan" -> Presence.DirectWan
    else -> Presence.Wan
}

/**
 * What a session should open INTO, chosen before it starts.
 *
 * [appId] is Nova's own `app_launcher::APP_ID_*` value and is wire API between
 * the two halves — the host routes on it twice: once to decide whether the
 * session is headless (`uses_virtual_display`: 2/3/4/5 always are) and once to
 * decide what to spawn. Label and id therefore live in one place. A mode whose
 * id has drifted is not a dead button, it is a session that opens on the wrong
 * desktop, which is far harder to recognise as a bug.
 *
 * [Desktop] is app 1, the one mode that mirrors the PC's physical monitor;
 * every other mode gets a virtual display at the phone's own resolution.
 */
enum class LaunchMode(val label: String, val appId: Int) {
    VirtualDesktop("VIRTUAL DESKTOP", 5),
    Desktop("DESKTOP (MIRROR)", 1),
    Steam("STEAM", 2),
    Xbox("XBOX", 3),
    RetroArch("RETROARCH", 4);

    companion object {
        /** What a card opens into until the user picks something else. */
        val Default = VirtualDesktop

        fun of(appId: Int): LaunchMode = entries.firstOrNull { it.appId == appId } ?: Default
    }
}

/** How long a wake watches for the PC to come back. Nova advertises within
 *  seconds of boot; a full cold start plus sign-in screen fits well inside. */
private const val WAKE_WINDOW_MS = 60_000L
/** How often the wake re-browses and re-probes while it waits. */
private const val WAKE_POLL_MS = 5_000L
/** A second burst of magic packets, for a radio that dropped the first. */
private const val WAKE_RESEND_MS = 20_000L

/**
 * The dashboard: what Echo shows when nothing is streaming.
 *
 * It renders [HostStore], not [HostDiscovery]. That inversion is the fix for
 * the vanishing-host bug — mDNS is now one *source of evidence* folded into a
 * persistent list, rather than the list itself, so a host survives Nova
 * restarting, the phone moving to cellular, and the app being killed.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun EchoDashboard(controller: EchoController, state: UiState) {
    val context = LocalContext.current
    val store = remember { HostStore.of(context) }
    val settings = remember { EchoSettings.of(context) }
    val prefs = settings.prefsState
    val known by store.hosts.collectAsState()

    // Browse only while this screen is up. During a session there is nothing to
    // choose, and a browse that outlives its UI is multicast traffic and a
    // wakelock nobody asked for.
    val discovery = remember { HostDiscovery(context) }
    DisposableEffect(discovery) {
        discovery.start()
        onDispose { discovery.stop() }
    }
    val found by discovery.hosts.collectAsState()
    val browsing by discovery.browsing.collectAsState()

    // Every sighting is folded into the store, so the card outlives the record
    // that produced it.
    LaunchedEffect(found) { found.forEach { store.observed(it) } }

    // A known host counts as on the LAN when a live record matches its identity,
    // or — before pairing has supplied one — the address it answers on.
    val onLan: Set<String> = remember(found, known) {
        known.filter { host ->
            found.any { seen ->
                (host.fingerprint.isNotBlank() && seen.fingerprint.equals(host.fingerprint, true)) ||
                    (host.lanAddress != null && seen.address == host.lanAddress)
            }
        }.map { it.id }.toSet()
    }

    // Reachability for hosts that are NOT on this LAN. Without this a cached
    // card could only ever say "offline", which is the one thing it often is
    // not: the host is usually up and announcing to its relay.
    //
    // The question asked is "is this host registered with its relay", not "is
    // the relay up". A relay running beside a switched-off Nova would answer a
    // TCP probe perfectly and put a live badge on a dead machine.
    var wan by remember { mutableStateOf(mapOf<String, RelayStatus>()) }
    var probeNonce by remember { mutableIntStateOf(0) }
    val filesDir = remember { context.filesDir.absolutePath }
    LaunchedEffect(known.map { it.id to it.relayUrl }, onLan, probeNonce) {
        // Sequential rather than parallel: this is background curiosity, not
        // something anyone is waiting on, and a burst of simultaneous TLS
        // handshakes on a phone radio is the kind of thing that wakes it up for
        // no reason.
        known.filter { it.id !in onLan && it.hasRelay }.forEach { host ->
            wan = wan + (host.id to Probe.hostRegistered(host, filesDir))
        }
    }

    // Which host the live session belongs to, so its badge can report the route
    // the engine actually took rather than what a probe guessed a moment ago.
    var activeHostId by remember { mutableStateOf<String?>(null) }
    LaunchedEffect(state.connected) { if (!state.connected) activeHostId = null }

    fun presence(host: KnownHost): Presence = when {
        // A live path outranks every probe. The engine classifies from the peer
        // the punch latched, which is the only source that can distinguish a
        // relay-signalled session that landed on the LAN from one that did not
        // — and no probe from here can tell those apart.
        host.id == activeHostId && state.transport != null -> transportPresence(state.transport)
        host.id in onLan -> Presence.Lan
        wan[host.id]?.registered == true -> Presence.RelayReady
        else -> Presence.Cached
    }

    // Which host a pairing handshake belongs to. The fingerprint arrives on an
    // event with nothing in it identifying the card that started the flow, so
    // the association has to be remembered here.
    var pairingId by remember { mutableStateOf<String?>(null) }
    LaunchedEffect(state.hostFingerprint) {
        val fingerprint = state.hostFingerprint
        val id = pairingId
        if (!fingerprint.isNullOrBlank() && id != null) {
            store.paired(id, fingerprint)
            pairingId = null
        }
    }

    // Which host the last stream attempt was for. Unlike `activeHostId` it is
    // not cleared when the session ends, because a dead pairing is reported by
    // the very error that ends it.
    var lastConnectId by remember { mutableStateOf<String?>(null) }

    var settingsOpen by remember { mutableStateOf(false) }
    var sheetHostId by remember { mutableStateOf<String?>(null) }
    var addOpen by remember { mutableStateOf(false) }
    val snackbar = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()

    fun say(message: String) {
        scope.launch { snackbar.showSnackbar(message) }
    }

    LaunchedEffect(state.pairingLost) {
        val code = state.pairingLost ?: return@LaunchedEffect
        lastConnectId?.let { store.pairingLost(it) }
        controller.pairingLostHandled()
        say(
            if (code == "host_identity_changed")
                "This PC has a new identity (reinstalled?). Tap it to pair again."
            else
                "This PC no longer trusts this device. Tap it to pair again."
        )
    }

    /**
     * Connect to [host], opening into the launch mode its card is set to. The
     * engine tries the LAN first, then the relay and hole punch.
     *
     * The unpaired and unroutable branches come first because they are not
     * failures of the launch mode — none is reachable on a host with no route,
     * and saying so is more use than a session that cannot open.
     */
    fun activate(host: KnownHost) {
        when {
            // A second tap on a card that is already connecting must not restart
            // the attempt: `connect` begins by stopping whatever is running.
            state.connected && activeHostId == host.id -> Unit
            !host.paired -> {
                val address = host.lanAddress
                if (address.isNullOrBlank()) {
                    say("No address to pair with — hold the card to set one.")
                } else {
                    pairingId = host.id
                    controller.pair(address, prefs.deviceName)
                }
            }
            // A relay is only needed to reach a host that is NOT on this
            // network. With a LAN address the cascade has a route to try.
            !host.streamable -> say("No route to this host — hold the card to set an address or a relay.")
            else -> {
                activeHostId = host.id
                lastConnectId = host.id
                controller.connect(host, prefs, host.launchAppId)
            }
        }
    }

    // ── Wake-on-LAN ─────────────────────────────────────────────────────────
    //
    // An explicit item in the card's menu, never what a tap does. Away
    // from home EVERY host looks OFFLINE: mDNS cannot see it, and the relay probe
    // may be pending or have failed. Only a real connect, which runs the whole
    // LAN → relay → punch cascade, can tell "asleep" from "elsewhere", so it must
    // never be replaced by a magic packet that only works on the PC's own LAN.
    //
    // Success is the host REAPPEARING (on the LAN,
    // or registered with its relay) — never "the packet was sent", which only
    // proves this phone has a radio.
    var wakingIds by remember { mutableStateOf(setOf<String>()) }
    val currentOnLan by rememberUpdatedState(onLan)
    val currentWan by rememberUpdatedState(wan)

    fun sendWake(host: KnownHost) = scope.launch {
        val mac = host.macAddress ?: return@launch
        val result = withContext(Dispatchers.IO) {
            runCatching { EchoNative.nativeWake(mac, host.lanAddress.orEmpty()) }
        }
        result.exceptionOrNull()?.let { say("Could not send the wake packet: ${it.message}") }
    }

    fun wake(host: KnownHost) {
        if (host.id in wakingIds) {
            // A second tap while waiting asks for another burst, not a new clock.
            sendWake(host)
            say("Still waking ${host.displayName} — sent again")
            return
        }
        wakingIds = wakingIds + host.id
        say("Waking ${host.displayName}…")
        scope.launch {
            sendWake(host).join()
            val start = System.currentTimeMillis()
            var resent = false
            var awake = false
            while (System.currentTimeMillis() - start < WAKE_WINDOW_MS) {
                delay(WAKE_POLL_MS)
                if (host.id in currentOnLan || currentWan[host.id]?.registered == true) {
                    awake = true
                    break
                }
                // A fresh browse and a fresh relay probe: Nova advertises within
                // seconds of booting, but a long-running browse reports a NEW
                // service on its own schedule.
                discovery.restart()
                probeNonce++
                if (!resent && System.currentTimeMillis() - start >= WAKE_RESEND_MS) {
                    resent = true
                    sendWake(host)
                }
            }
            wakingIds = wakingIds - host.id
            say(
                if (awake) "${host.displayName} is awake"
                else "${host.displayName} did not wake — check the PC's BIOS wake-on-LAN setting, " +
                    "and that this phone is on the same network"
            )
        }
    }

    Scaffold(
        containerColor = Void,
        snackbarHost = { SnackbarHost(snackbar) },
        topBar = {
            TopAppBar(
                // Borderless: no elevation, no divider, no container tint. The
                // bar is a place to put the logo and the gear, not a surface.
                colors = TopAppBarDefaults.topAppBarColors(
                    containerColor = Color.Transparent,
                    scrolledContainerColor = Color.Transparent,
                ),
                title = {
                    Text(
                        "ECHO",
                        style = MaterialTheme.typography.headlineMedium,
                        color = Ion,
                        fontSize = 22.sp,
                    )
                },
                actions = {
                    IconButton(onClick = { settingsOpen = true }) {
                        Icon(Icons.Filled.Settings, contentDescription = "Settings", tint = TextDim)
                    }
                },
            )
        },
    ) { padding ->
        Column(
            Modifier
                .padding(padding)
                .fillMaxSize()
                .padding(horizontal = 20.dp)
                .verticalScroll(rememberScrollState()),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            StatusLine(state)

            state.pin?.let { pin -> PinCard(pin) }

            state.error?.let { message ->
                Text(message, color = Crimson, style = Telemetry.copy(color = Crimson, fontSize = 12.sp))
            }

            SectionHeader(
                title = if (known.isEmpty()) "NO HOSTS" else "HOSTS",
                trailing = if (browsing) "SCANNING" else "IDLE",
                trailingAccent = if (browsing) Ion else TextDim,
                onAction = {
                    discovery.restart()
                    probeNonce++
                },
                actionLabel = "RESCAN",
            )

            if (known.isEmpty()) {
                EmptyState(browsing)
            } else {
                known.forEach { host ->
                    HostCard(
                        host = host,
                        presence = presence(host),
                        relay = wan[host.id],
                        showTelemetry = prefs.showTelemetry,
                        busy = state.connected && !state.streaming && host.id == activeHostId,
                        waking = host.id in wakingIds,
                        onTap = { activate(host) },
                        onMenu = { sheetHostId = host.id },
                    )
                }
            }

            TextButton(onClick = { addOpen = true }) {
                Text("+ ADD HOST MANUALLY", style = TelemetryStrong.copy(color = Ion))
            }

            HorizontalDivider(color = Edge)

            // Identity and the raw event log are the two things that made this
            // screen read as a test harness. Both are still one switch away.
            if (prefs.showTelemetry) {
                Text("THIS DEVICE", style = MaterialTheme.typography.labelSmall, color = TextDim)
                Text(state.myFingerprint, style = Telemetry)
                if (state.log.isNotEmpty()) {
                    Text("EVENT LOG", style = MaterialTheme.typography.labelSmall, color = TextDim)
                    state.log.forEach { Text(it, style = Telemetry) }
                }
            }

            Spacer(Modifier.height(24.dp))
        }
    }

    if (settingsOpen) {
        SettingsSheet(
            settings = settings,
            controller = controller,
            micEnabled = state.micEnabled,
            micActive = state.micActive,
            micProblem = state.micProblem,
            onDismiss = { settingsOpen = false },
        )
    }

    sheetHostId?.let { id ->
        // Resolved from the live list rather than captured, so an edit made in
        // the sheet is reflected by the sheet itself. A host forgotten from
        // inside it simply closes it.
        val host = known.firstOrNull { it.id == id }
        if (host == null) {
            sheetHostId = null
        } else {
            HostSheet(
                host = host,
                presence = presence(host),
                store = store,
                controller = controller,
                showTelemetry = prefs.showTelemetry,
                waking = host.id in wakingIds,
                onWake = { sheetHostId = null; wake(host) },
                onConnect = { sheetHostId = null; activate(host) },
                onDismiss = { sheetHostId = null },
            )
        }
    }

    if (addOpen) {
        AddHostDialog(
            onDismiss = { addOpen = false },
            onAdd = { name, address, port ->
                sheetHostId = store.addManual(name, address, port)
                addOpen = false
            },
        )
    }
}

@Composable
private fun StatusLine(state: UiState) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        val live = state.connected || state.streaming
        Box(
            Modifier
                .size(7.dp)
                .background(if (live) Matrix else TextDim, RoundedCornerShape(4.dp))
        )
        Text(state.status.uppercase(), style = TelemetryStrong)
    }
}

@Composable
private fun PinCard(pin: String) {
    Card(
        Modifier.fillMaxWidth(),
        colors = CardDefaults.cardColors(containerColor = Carbon),
        border = BorderStroke(1.dp, Ion),
        shape = RoundedCornerShape(6.dp),
    ) {
        Column(
            Modifier.fillMaxWidth().padding(16.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Text("TYPE THIS PIN INTO NOVA", style = MaterialTheme.typography.labelSmall, color = TextDim)
            Text(
                pin,
                style = TelemetryStrong.copy(fontSize = 44.sp, color = Ion, letterSpacing = 8.sp),
                textAlign = TextAlign.Center,
            )
        }
    }
}

@Composable
private fun SectionHeader(
    title: String,
    trailing: String,
    trailingAccent: Color,
    actionLabel: String,
    onAction: () -> Unit,
) {
    Row(
        Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            Text(title, style = MaterialTheme.typography.titleSmall, color = Text)
            Text(trailing, style = Telemetry.copy(color = trailingAccent))
        }
        TextButton(onClick = onAction) {
            Text(actionLabel, style = TelemetryStrong.copy(color = Ion))
        }
    }
}

@Composable
private fun EmptyState(browsing: Boolean) {
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Text(
            if (browsing) "Listening for Nova on this network…"
            else "Nothing answered on this network.",
            style = Telemetry.copy(fontSize = 12.sp),
        )
        Text(
            "Check the phone and the PC are on the same Wi-Fi and that Nova is running. " +
                "A host added by hand stays on this screen even when it cannot be seen.",
            style = Telemetry,
        )
    }
}

/**
 * One machine.
 *
 * Tap connects. Hold, or the ⋮, opens the menu: wake, launch mode, addresses,
 * forget. There is no double-tap, deliberately — a detector that listens for one
 * must hold every single tap back ~300 ms to rule it out.
 */
@Composable
private fun HostCard(
    host: KnownHost,
    presence: Presence,
    relay: RelayStatus?,
    showTelemetry: Boolean,
    busy: Boolean,
    /** A wake is in flight for this host. */
    waking: Boolean,
    onTap: () -> Unit,
    onMenu: () -> Unit,
) {
    // Amber while waking: neither the dim of OFFLINE nor the green that only
    // "the network answered" may wear.
    val accent = if (waking) Amber else presence.accent()

    // The gesture detector is keyed on Unit so a recomposition never restarts it
    // mid-gesture — which means it captures the FIRST callbacks it is given, and
    // those close over state that moves (this host's current record). rememberUpdatedState is what keeps the frozen detector
    // calling today's lambdas.
    val currentTap by rememberUpdatedState(onTap)
    val currentMenu by rememberUpdatedState(onMenu)

    // combinedClickable brought its own ripple and its own semantics; a raw
    // pointerInput brings neither. Both are re-supplied here rather than
    // dropped: without the first the card stops acknowledging touches at all,
    // and without the second it becomes invisible to TalkBack.
    val interaction = remember { MutableInteractionSource() }
    Card(
        modifier = Modifier
            .fillMaxWidth()
            .indication(interaction, ripple())
            .pointerInput(Unit) {
                detectTapGestures(
                    // Feeds the ripple above. onPress is the only hook that
                    // knows where the finger landed and when it left, which is
                    // exactly what a bounded ripple needs.
                    onPress = { offset ->
                        val press = PressInteraction.Press(offset)
                        interaction.emit(press)
                        if (tryAwaitRelease()) interaction.emit(PressInteraction.Release(press))
                        else interaction.emit(PressInteraction.Cancel(press))
                    },
                    onTap = { currentTap() },
                    onLongPress = { currentMenu() },
                )
            }
            .semantics(mergeDescendants = true) {
                onClick(label = if (host.paired) "Connect" else "Pair") {
                    currentTap(); true
                }
                onLongClick(label = "Host menu") { currentMenu(); true }
            },
        colors = CardDefaults.cardColors(containerColor = Carbon),
        // The border is the glow: an online host is outlined in its accent, a
        // cached one in the hairline edge. It reads at a glance across a room,
        // which a text label does not.
        border = BorderStroke(1.dp, if (presence == Presence.Cached) Edge else accent.copy(alpha = 0.55f)),
        shape = RoundedCornerShape(6.dp),
    ) {
        Column(Modifier.fillMaxWidth()) {
            Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(7.dp)) {
                Row(
                    Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Text(
                        host.displayName,
                        modifier = Modifier.weight(1f),
                        color = Text,
                        fontSize = 17.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                    Badge(if (waking) "WAKING…" else presence.label(), accent)
                    IconButton(onClick = onMenu, modifier = Modifier.size(32.dp)) {
                        Icon(
                            Icons.Filled.MoreVert,
                            contentDescription = "Menu for ${host.displayName}",
                            tint = TextDim,
                            modifier = Modifier.size(18.dp),
                        )
                    }
                }

                Text(
                    "ENDPOINT: " + (host.lanAddress?.let { "$it:${host.port}" }
                        ?: host.wanEndpoint
                        ?: "not set"),
                    style = Telemetry,
                )

                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    Tag(if (host.paired) "PAIRED" else "NOT PAIRED", if (host.paired) Matrix else Amber)
                    Tag(if (host.hasRelay) "RELAY" else "NO RELAY", if (host.hasRelay) Ion else TextDim)
                }

                // What a tap will do, or why the badge says what it says.
                val hint = when {
                    busy -> "session starting…"
                    waking -> "MAGIC PACKET SENT — WATCHING FOR THE PC TO COME ONLINE"
                    !host.paired -> "TAP TO PAIR — Nova shows a PIN on the PC"
                    !host.streamable -> "HOLD FOR THE MENU AND SET AN ADDRESS — no route to try"
                    // Reachable here and nowhere else. Worth saying plainly rather
                    // than letting the user discover it on the train.
                    !host.hasRelay -> "LAN ONLY — add a relay to reach this host from elsewhere"
                    // Why the badge says OFFLINE, in the relay's own words. Without
                    // this the card states a conclusion and withholds the evidence,
                    // which is the difference between "it is broken" and "the relay
                    // is up and this host is not announcing to it".
                    presence == Presence.Cached && relay != null && relay.detail.isNotBlank() ->
                        relay.detail.uppercase()
                    else -> "TAP TO CONNECT — ${host.launchMode.label}"
                }
                hint?.let { Text(it, style = Telemetry.copy(color = if (host.streamable) TextDim else Amber)) }

                if (showTelemetry) {
                    HorizontalDivider(color = Edge)
                    Text("NOVA FP  ${host.fingerprint.ifBlank { "—" }}", style = Telemetry)
                    Text("RELAY FP ${host.relayPin ?: "—"}", style = Telemetry)
                    host.relayUrl?.let { Text("RELAY    $it", style = Telemetry) }
                }
            }

        }
    }
}

@Composable
fun Badge(text: String, accent: Color) {
    Box(
        Modifier
            .background(accent.copy(alpha = 0.10f), RoundedCornerShape(3.dp))
            .border(1.dp, accent.copy(alpha = 0.55f), RoundedCornerShape(3.dp))
            .padding(horizontal = 7.dp, vertical = 3.dp)
    ) {
        Text(text, style = TelemetryStrong.copy(color = accent, fontSize = 10.sp))
    }
}

@Composable
private fun Tag(text: String, accent: Color) {
    Text(text, style = Telemetry.copy(color = accent, fontSize = 10.sp, fontWeight = FontWeight.Bold))
}
