package com.nova.echo

import android.app.Activity
import android.content.Context
import android.content.ContextWrapper
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.util.Log
import android.view.KeyEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.viewinterop.AndroidView

class MainActivity : ComponentActivity() {

    private lateinit var controller: EchoController

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // A stream is not a video the user scrubs; letting the screen sleep
        // mid-session is never what they meant.
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)

        // API 33+ hides a foreground service's notification without this. The
        // service itself still runs either way, so the request is best-effort
        // and never gates streaming on an answer.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) !=
                PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(android.Manifest.permission.POST_NOTIFICATIONS), 1)
        }

        // Process-scoped, and `of` runs `init()` exactly once. Re-entering the
        // app after an Activity teardown therefore finds the SAME controller,
        // still holding its handle and its decoder.
        controller = EchoController.of(applicationContext)

        setContent {
            EchoTheme {
                // Pure black rather than the theme surface: this is the ground
                // the video sits on, and any lift at all glows around the frame
                // on an OLED panel.
                Surface(color = Void) { EchoScreen(controller) }
            }
        }
    }

    override fun onPause() {
        super.onPause()
        // Leaving the app mid-keystroke means the key-up never sends. The
        // session keeps running (the foreground service sees to that), so
        // without this the host is left holding a key indefinitely.
        controller.releaseAllInput()
    }

    override fun onDestroy() {
        super.onDestroy()
        // The session is NOT ended here, and that is the point of the hoist.
        // This Activity is destroyed for reasons that have nothing to do with
        // the user wanting to stop streaming — a rotation, a memory-pressure
        // teardown while backgrounded, "don't keep activities". The session
        // belongs to the process and [EchoService] is what keeps that alive.
        //
        // The deliberate ends are: the Stop button, and swiping the task away
        // (EchoService.onTaskRemoved). Both are the user saying so.
        //
        // Input is released because a key held at teardown would otherwise
        // stay held on the host — the same reason `onPause` does it.
        controller.releaseAllInput()
    }

    /**
     * Keyboard input is taken here rather than in the SurfaceView.
     *
     * A Compose `AndroidView` does not reliably hold focus — Compose owns the
     * focus system, and an embedded View can sit unfocused for a whole session.
     * Key events then never reach it and Android handles them as local
     * shortcuts, which is why typing did nothing and stray keys opened the
     * phone's own menus. `dispatchKeyEvent` sees every key the window receives,
     * before focus is consulted at all.
     */
    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (!controller.state.streaming || !controller.inputEnabled) {
            return super.dispatchKeyEvent(event)
        }
        // Left with the system: Back is how the user escapes a fullscreen
        // stream, and volume belongs to whatever is playing locally.
        when (event.keyCode) {
            KeyEvent.KEYCODE_BACK,
            KeyEvent.KEYCODE_VOLUME_UP,
            KeyEvent.KEYCODE_VOLUME_DOWN,
            KeyEvent.KEYCODE_VOLUME_MUTE,
            KeyEvent.KEYCODE_POWER -> return super.dispatchKeyEvent(event)
        }

        // Controllers first, and BELOW the escape-hatch list above rather than
        // above it. Many pads send KEYCODE_BACK for their select button, but
        // Back is also the only way out of a fullscreen stream once the pointer
        // is captured — so it stays with the system whatever sent it, and
        // select comes from KEYCODE_BUTTON_SELECT instead.
        //
        // This is also the fix for the d-pad conflict: [Keycodes] maps
        // KEYCODE_DPAD_UP to VK arrow-up, so before this line a controller's
        // d-pad typed arrow keys at the host. ControllerHandler claims the
        // event only when the DEVICE is a gamepad, so a real keyboard's arrows
        // still reach the branch below.
        if (controller.gamepads.onKey(event)) return true

        when (event.action) {
            KeyEvent.ACTION_DOWN -> {
                // Android's auto-repeat is discarded: Windows generates its own
                // from the held key, so forwarding both doubles the rate.
                if (event.repeatCount == 0) {
                    controller.key(event.keyCode, true, event.metaState)
                }
            }
            KeyEvent.ACTION_UP -> controller.key(event.keyCode, false, event.metaState)
        }
        // Consumed either way. Letting an unmapped key fall through is what let
        // the phone act on keys meant for the PC.
        return true
    }
}

@Composable
private fun EchoScreen(controller: EchoController) {
    val state = controller.state

    // SurfaceView rather than TextureView: it gets a hardware overlay plane, so
    // decoded frames reach the display without a GPU composite step. On a
    // latency-sensitive stream that difference is the point.
    // Kept so the streaming overlay can hand the mouse back and forth.
    var view by remember { mutableStateOf<StreamSurfaceView?>(null) }
    var controlsVisible by rememberSaveable { mutableStateOf(false) }
    var inputEnabled by rememberSaveable { mutableStateOf(true) }
    var touchAsPointer by rememberSaveable { mutableStateOf(false) }
    // Native Windows touch rather than a synthesised mouse. A second flag and
    // not a mode enum because that is what the two questions actually are —
    // "should touch reach the PC at all" and "as what" — and because the view
    // resolves the overlap itself: absolute wins when both are set.
    var absoluteTouch by rememberSaveable { mutableStateOf(false) }
    // Pointer capture is now opt-in. Grabbing it automatically hid the cursor
    // and swallowed the touchscreen, which left no way to reach the controls.
    var captureMouse by rememberSaveable { mutableStateOf(false) }
    var lastSource by remember { mutableStateOf("none") }
    var captureWhy by remember { mutableStateOf("") }
    var captureEverHeld by remember { mutableStateOf(false) }
    // Whether the phone's own keyboard is over the stream, so the mouse can be
    // handed back while it is — a captured pointer cannot tap a key.
    var keyboardVisible by remember { mutableStateOf(false) }

    // Requested on first use rather than at launch: a microphone prompt before
    // the user has asked for a microphone is the kind of thing people decline
    // reflexively, and a declined permission is much harder to recover from
    // than an un-asked one.
    val context = LocalContext.current

    // Landscape while a stream is up, the device's own choice otherwise. The
    // manifest no longer locks it (see the comment there), so the dashboard,
    // pairing and settings work in portrait — including on a folded phone's
    // outer screen. Keyed on `streaming`, which a handover deliberately leaves
    // true (`path_resuming`), so a network blip never flips the picture; it
    // goes false only where the stream UI is replaced by the dashboard anyway.
    // The rotation does not recreate the Activity (configChanges covers it), so
    // the decoder's Surface survives and just reports a new size.
    val activity = remember(context) { context.findActivity() }
    LaunchedEffect(activity, state.streaming) {
        activity?.requestedOrientation =
            if (state.streaming) ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE
            else ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
    }

    // HDR window only while an HDR10 stream is up. The video layer carries its
    // own PQ dataspace, but the window above it decides how Android treats the
    // app's brightness and colour as a whole; left at the default it composites
    // an SDR window over an HDR layer.
    val hdrActive = state.streaming && state.hdr
    LaunchedEffect(activity, hdrActive) {
        val window = activity?.window ?: return@LaunchedEffect
        window.colorMode =
            if (hdrActive) ActivityInfo.COLOR_MODE_HDR else ActivityInfo.COLOR_MODE_DEFAULT
        Log.i("EchoVideo", "window colour mode: ${if (hdrActive) "HDR" else "default"}")
    }

    // Read live rather than snapshotted: the Clean UI switch is in the same
    // settings sheet the dashboard opens, and `prefsState` is Compose state, so
    // flipping it recomposes the overlay while a stream is running.
    val settings = remember { EchoSettings.of(context) }
    val micPermission = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { granted -> controller.onMicPermissionResult(granted) }

    Box(Modifier.fillMaxSize()) {
        AndroidView(
            modifier = Modifier.fillMaxSize(),
            factory = { ctx ->
                StreamSurfaceView(ctx).apply {
                    controller.let { this.controller = it }
                    onDiagnostic = { lastSource = it }
                    onCaptureChanged = {
                        // Remembered because the panel that displays this
                        // releases capture to open, so the live value is always
                        // false by the time it can be read. "It has worked at
                        // least once" is the fact worth surviving that.
                        if (it) captureEverHeld = true
                    }
                    onCaptureDiagnosis = { captureWhy = it }
                    onKeyboardVisibility = { keyboardVisible = it }
                    view = this
                    holder.addCallback(object : SurfaceHolder.Callback {
                        override fun surfaceCreated(h: SurfaceHolder) {
                            controller.surface = h.surface
                        }
                        override fun surfaceChanged(h: SurfaceHolder, f: Int, w: Int, ht: Int) {
                            // Not a no-op: Android can hand over a DIFFERENT
                            // Surface here without a destroy/create pair
                            // (format and size changes both do it), and a
                            // decoder still pointed at the previous one
                            // renders where nobody is looking. Re-pushing an
                            // unchanged Surface is harmless — the swap is
                            // idempotent — so this always assigns rather than
                            // trying to detect the interesting case.
                            controller.surface = h.surface
                        }
                        override fun surfaceDestroyed(h: SurfaceHolder) {
                            // Only if it is still ours. A second instance of this
                            // Activity creates its Surface before the first one
                            // loses its own; clearing blindly left the new screen
                            // black ("no surface to decode onto").
                            if (controller.surface === h.surface) controller.surface = null
                        }
                    })
                }
            },
        )

        // Push the toggles down whenever they change. The controller carries
        // the master switch because the Activity's key dispatch reads it too.
        LaunchedEffect(view, inputEnabled, touchAsPointer, absoluteTouch) {
            controller.inputEnabled = inputEnabled
            view?.inputEnabled = inputEnabled
            view?.touchAsPointer = touchAsPointer
            view?.absoluteTouch = absoluteTouch
            // Whatever the host is holding belongs to the mode that was on when it
            // was pressed. Switching modes with a finger down would otherwise
            // strand it — the new mode has no idea it exists to release it.
            view?.releaseAllTouchInput()
        }

        // Turn capture on by itself when a mouse is actually attached. Leaving
        // it to a switch the user has to find means the default experience is
        // two cursors and a washed-out picture (Android's cursor overlay knocks
        // the video off its hardware overlay plane, which changes how the frame
        // is composited).
        LaunchedEffect(state.streaming, view) {
            // Retried rather than checked once: a Bluetooth mouse can finish
            // enumerating seconds after the stream starts, and a single check at
            // the wrong moment left capture switched off for the whole session
            // with no indication why.
            repeat(20) {
                if (!state.streaming) return@LaunchedEffect
                if (view?.hasCaptureCompatibleDevice() == true) {
                    captureMouse = true
                    return@LaunchedEffect
                }
                kotlinx.coroutines.delay(500)
            }
        }

        // Capture only when asked, and never while the controls or the phone's
        // own keyboard are open — a captured pointer can click neither.
        LaunchedEffect(state.streaming, view, controlsVisible, captureMouse, keyboardVisible) {
            val v = view ?: return@LaunchedEffect
            if (state.streaming && captureMouse && !controlsVisible && !keyboardVisible) v.captureMouse()
            else v.releaseMouse()
        }

        // Nothing on the video surface reaches the PC while the menu is open.
        LaunchedEffect(view, state.streaming, controlsVisible) {
            view?.overlayOpen = state.streaming && controlsVisible
        }

        // Opening the controls stops input mid-gesture, so anything held has to
        // be let go or it stays held on the host.
        LaunchedEffect(controlsVisible, inputEnabled) {
            if (controlsVisible || !inputEnabled) controller.releaseAllInput()
        }

        if (state.streaming) {
            // Back is the natural "get me out" gesture, and it is the only one
            // available once the pointer is captured and the panel is hidden.
            BackHandler(enabled = true) {
                if (controlsVisible) controller.stop() else controlsVisible = true
            }
            StreamMenu(
                visible = controlsVisible,
                status = state.status,
                transport = state.transport,
                lastSource = lastSource,
                captureEverHeld = captureEverHeld,
                captureWhy = captureWhy,
                inputEnabled = inputEnabled,
                onInputEnabled = { inputEnabled = it },
                // The view keeps its two flags; absolute wins there when both are set.
                touchMode = when {
                    absoluteTouch -> TouchMode.Touch
                    touchAsPointer -> TouchMode.Pointer
                    else -> TouchMode.Off
                },
                onTouchMode = {
                    touchAsPointer = it == TouchMode.Pointer
                    absoluteTouch = it == TouchMode.Touch
                },
                captureMouse = captureMouse,
                onCaptureMouse = { captureMouse = it },
                syncEnabled = state.syncEnabled,
                videoDelayMs = state.videoDelayMs,
                onSyncEnabled = { controller.setSyncEnabled(it) },
                micEnabled = state.micEnabled,
                micActive = state.micActive,
                micProblem = state.micProblem,
                onMicEnabled = { wanted ->
                    val granted = context.checkSelfPermission(android.Manifest.permission.RECORD_AUDIO) ==
                        PackageManager.PERMISSION_GRANTED
                    when {
                        !wanted -> controller.setMicEnabled(false)
                        // Record the intent first, so the capture starts by
                        // itself the moment the permission callback returns —
                        // otherwise the user has to flip the switch twice.
                        granted -> controller.setMicEnabled(true)
                        else -> {
                            controller.setMicEnabled(true)
                            micPermission.launch(android.Manifest.permission.RECORD_AUDIO)
                        }
                    }
                },
                cleanUi = settings.prefsState.cleanUi,
                onCleanUi = { on -> settings.edit { it.copy(cleanUi = on) } },
                onKeyboard = { view?.toggleSoftKeyboard() },
                onToggle = { controlsVisible = !controlsVisible },
                onMenuBounds = { view?.menuButtonBounds = it },
                onStop = { controlsVisible = false; controller.stop() },
                stats = { controller.stats() },
            )
        } else {
            EchoDashboard(controller, state)
        }
    }

    // Leaving the stream must release the pointer, or the mouse is stuck.
    LaunchedEffect(state.streaming) { if (!state.streaming) controlsVisible = false }
}

/** The Activity behind a Compose context, unwrapping any theme wrappers. */
private tailrec fun Context.findActivity(): Activity? = when (this) {
    is Activity -> this
    is ContextWrapper -> baseContext.findActivity()
    else -> null
}
