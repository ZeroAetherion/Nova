package com.nova.echo

import android.graphics.SurfaceTexture
import android.opengl.EGL14
import android.opengl.EGLConfig
import android.opengl.EGLContext
import android.opengl.EGLDisplay
import android.opengl.EGLExt
import android.opengl.EGLSurface
import android.opengl.GLES11Ext
import android.opengl.GLES30
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import android.view.Surface
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * Draws HDR10 pictures with the GPU so a Pixel shows them with deep blacks.
 *
 * Measured on a Pixel 9 Pro XL (Android 17) with `dumpsys SurfaceFlinger`: a
 * full-screen PQ layer goes to the display's own overlay hardware (DEVICE), whose
 * HDR mapping looks washed out. When SurfaceFlinger composites on the GPU instead
 * (CLIENT: Recents, or "Disable HW overlays"), the same picture is right.
 *
 * Drawing it ourselves is not enough by itself: RGBA1010102 in BT.2020 PQ is
 * still DEVICE. **A full-screen RGBA_FP16 PQ buffer is CLIENT**, with overlays
 * left enabled, so the pixel format here is the fix. Do not "optimise" it to 10
 * bits. Ruled out: display LUTs (CLIENT, but they bypass the system's tone
 * mapping), dropping COMPOSER_OVERLAY usage (still DEVICE), BT.709/Adobe PQ tags
 * (CLIENT, but they clip the gamut).
 *
 * The decoder writes into [input]; each picture is converted YUV -> RGB and
 * presented as PQ code values. Nothing is tone mapped here; the system does that.
 */
class HdrGpuRenderer private constructor(
    private var output: Surface,
    private val limited: Boolean,
    private val onError: (String) -> Unit,
) {
    private val worker = HandlerThread("echo-hdr-gpu", android.os.Process.THREAD_PRIORITY_DISPLAY)
    private lateinit var handler: Handler

    private var display: EGLDisplay = EGL14.EGL_NO_DISPLAY
    private var context: EGLContext = EGL14.EGL_NO_CONTEXT
    private var config: EGLConfig? = null
    private var window: EGLSurface = EGL14.EGL_NO_SURFACE
    private var program = 0
    private var texture = 0
    private var uTransform = 0
    private lateinit var frames: SurfaceTexture
    private val transform = FloatArray(16)
    private var failed = false
    private var drawn = false
    /** Set when the caller stopped waiting and is decoding straight to the screen. */
    @Volatile private var abandoned = false

    /** Where the decoder renders. */
    lateinit var input: Surface
        private set

    private fun start(width: Int, height: Int) {
        worker.start()
        handler = Handler(worker.looper)
        var problem: Throwable? = null
        val ready = CountDownLatch(1)
        handler.post {
            try {
                open(width, height)
            } catch (e: Throwable) {
                problem = e
                close()
            }
            ready.countDown()
        }
        if (!ready.await(3, TimeUnit.SECONDS)) {
            // A late open must not take the Surface from the decoder that now has it.
            abandoned = true
            handler.post { close() }
            worker.quitSafely()
            error("the GPU did not answer")
        }
        problem?.let { worker.quitSafely(); throw it }
    }

    private fun open(width: Int, height: Int) {
        display = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY)
        val version = IntArray(2)
        check(EGL14.eglInitialize(display, version, 0, version, 1)) { "eglInitialize failed" }
        val extensions = EGL14.eglQueryString(display, EGL14.EGL_EXTENSIONS).orEmpty()
        check("EGL_EXT_gl_colorspace_bt2020_pq" in extensions) { "no BT.2020 PQ surfaces" }

        val configs = arrayOfNulls<EGLConfig>(1)
        val count = IntArray(1)
        EGL14.eglChooseConfig(
            display,
            intArrayOf(
                EGL14.EGL_RENDERABLE_TYPE, EGLExt.EGL_OPENGL_ES3_BIT_KHR,
                EGL14.EGL_SURFACE_TYPE, EGL14.EGL_WINDOW_BIT,
                EGL_COLOR_COMPONENT_TYPE_EXT, EGL_COLOR_COMPONENT_TYPE_FLOAT_EXT,
                EGL14.EGL_RED_SIZE, 16, EGL14.EGL_GREEN_SIZE, 16, EGL14.EGL_BLUE_SIZE, 16,
                EGL14.EGL_ALPHA_SIZE, 16,
                EGL14.EGL_NONE,
            ), 0, configs, 0, 1, count, 0,
        )
        config = checkNotNull(configs[0].takeIf { count[0] > 0 }) { "no RGBA_FP16 config" }
        context = EGL14.eglCreateContext(
            display, config, EGL14.EGL_NO_CONTEXT,
            intArrayOf(EGL14.EGL_CONTEXT_CLIENT_VERSION, 3, EGL14.EGL_NONE), 0,
        )
        check(context != EGL14.EGL_NO_CONTEXT) { "no OpenGL ES 3 context" }
        // No window yet. Everything a driver can refuse or be slow at happens before
        // the screen's Surface is touched: while EGL holds it, no decoder can.
        check(EGL14.eglMakeCurrent(display, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, context)) {
            "no surfaceless context"
        }
        // The sampler scale below was measured on Mali. Tensor G5 has a PowerVR GPU,
        // where a wrong scale would tint every grey, so it keeps the direct path.
        val gpu = GLES30.glGetString(GLES30.GL_RENDERER).orEmpty()
        check("Mali" in gpu) { "colours not measured on this GPU ($gpu)" }
        check("GL_EXT_YUV_target" in GLES30.glGetString(GLES30.GL_EXTENSIONS).orEmpty()) { "no raw YUV sampling" }

        program = link(VERTEX, FRAGMENT)
        GLES30.glUseProgram(program)
        uTransform = GLES30.glGetUniformLocation(program, "uTransform")
        GLES30.glUniform1i(GLES30.glGetUniformLocation(program, "uFrame"), 0)
        // 10-bit code values: limited is 64..940 luma, 64..960 chroma. The Mali
        // sampler returns code / 1020, not / 1023 (read back: 64 -> 0.06275,
        // 512 -> 0.50196); over 1023, neutral greys came out magenta.
        val offset = GLES30.glGetUniformLocation(program, "uOffset")
        val gain = GLES30.glGetUniformLocation(program, "uGain")
        val one = 1020f
        if (limited) {
            GLES30.glUniform3f(offset, 64 / one, 512 / one, 512 / one)
            GLES30.glUniform2f(gain, one / 876, one / 896)
        } else {
            GLES30.glUniform3f(offset, 0f, 512 / one, 512 / one)
            GLES30.glUniform2f(gain, one / 1023, one / 1023)
        }

        val ids = IntArray(1)
        GLES30.glGenTextures(1, ids, 0)
        texture = ids[0]
        GLES30.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, texture)
        for ((k, v) in listOf(
            GLES30.GL_TEXTURE_MIN_FILTER to GLES30.GL_LINEAR, GLES30.GL_TEXTURE_MAG_FILTER to GLES30.GL_LINEAR,
            GLES30.GL_TEXTURE_WRAP_S to GLES30.GL_CLAMP_TO_EDGE, GLES30.GL_TEXTURE_WRAP_T to GLES30.GL_CLAMP_TO_EDGE,
        )) GLES30.glTexParameteri(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, k, v)

        frames = SurfaceTexture(texture)
        frames.setDefaultBufferSize(width, height)
        frames.setOnFrameAvailableListener({ draw() }, handler)
        input = Surface(frames)
        openWindow()
    }

    private fun openWindow() {
        check(!abandoned) { "opened too late" }
        window = EGL14.eglCreateWindowSurface(
            display, config, output,
            intArrayOf(EGL_GL_COLORSPACE_KHR, EGL_GL_COLORSPACE_BT2020_PQ_EXT, EGL14.EGL_NONE), 0,
        )
        check(window != EGL14.EGL_NO_SURFACE) { "no PQ window surface (0x${EGL14.eglGetError().toString(16)})" }
        check(EGL14.eglMakeCurrent(display, window, window, context)) { "eglMakeCurrent failed" }
        // Never wait for vsync: a late picture is replaced, not queued behind.
        EGL14.eglSwapInterval(display, 0)
    }

    /** Draw to [next] from now on. The decoder keeps running and is not told. */
    fun retarget(next: Surface) {
        handler.post {
            if (context == EGL14.EGL_NO_CONTEXT) return@post
            try {
                EGL14.eglMakeCurrent(display, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT)
                EGL14.eglDestroySurface(display, window)
                window = EGL14.EGL_NO_SURFACE
                output = next
                openWindow()
                draw()
            } catch (e: Exception) {
                fail(e)
            }
        }
    }

    private fun fail(e: Exception) {
        // A Surface that has just gone away is the app being backgrounded, not a
        // GPU fault: the player is about to release or retarget this renderer.
        if (failed || !output.isValid) return
        failed = true
        onError("HDR GPU renderer: ${e.message}")
    }

    private fun draw() {
        if (failed || window == EGL14.EGL_NO_SURFACE) return
        try {
            frames.updateTexImage()
            frames.getTransformMatrix(transform)
            // Asked every time: the Surface is resized by a rotation.
            val size = IntArray(2)
            EGL14.eglQuerySurface(display, window, EGL14.EGL_WIDTH, size, 0)
            EGL14.eglQuerySurface(display, window, EGL14.EGL_HEIGHT, size, 1)
            GLES30.glViewport(0, 0, size[0], size[1])
            GLES30.glUniformMatrix4fv(uTransform, 1, false, transform, 0)
            GLES30.glDrawArrays(GLES30.GL_TRIANGLE_STRIP, 0, 4)
            if (!drawn) {
                // A driver that accepted everything and cannot draw shows black
                // and throws nothing. Asked once: glGetError stalls some drivers.
                val error = GLES30.glGetError()
                check(error == GLES30.GL_NO_ERROR) { "draw failed (0x${error.toString(16)})" }
                drawn = true
            }
            check(EGL14.eglSwapBuffers(display, window)) { "swap failed (0x${EGL14.eglGetError().toString(16)})" }
        } catch (e: Exception) {
            fail(e)
        }
    }

    private fun link(vertex: String, fragment: String): Int {
        fun compile(type: Int, source: String): Int {
            val s = GLES30.glCreateShader(type)
            GLES30.glShaderSource(s, source)
            GLES30.glCompileShader(s)
            val ok = IntArray(1)
            GLES30.glGetShaderiv(s, GLES30.GL_COMPILE_STATUS, ok, 0)
            check(ok[0] != 0) { "shader: ${GLES30.glGetShaderInfoLog(s)}" }
            return s
        }
        val p = GLES30.glCreateProgram()
        GLES30.glAttachShader(p, compile(GLES30.GL_VERTEX_SHADER, vertex))
        GLES30.glAttachShader(p, compile(GLES30.GL_FRAGMENT_SHADER, fragment))
        GLES30.glLinkProgram(p)
        val ok = IntArray(1)
        GLES30.glGetProgramiv(p, GLES30.GL_LINK_STATUS, ok, 0)
        check(ok[0] != 0) { "link: ${GLES30.glGetProgramInfoLog(p)}" }
        return p
    }

    private fun close() {
        if (::input.isInitialized) input.release()
        if (::frames.isInitialized) frames.release()
        if (display != EGL14.EGL_NO_DISPLAY) {
            EGL14.eglMakeCurrent(display, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT)
            if (window != EGL14.EGL_NO_SURFACE) EGL14.eglDestroySurface(display, window)
            if (context != EGL14.EGL_NO_CONTEXT) EGL14.eglDestroyContext(display, context)
            // Not eglTerminate: the display is shared with the app's own UI.
        }
        window = EGL14.EGL_NO_SURFACE
        context = EGL14.EGL_NO_CONTEXT
    }

    /** Call after the decoder is released. Waits, so the Surface is free on return. */
    fun release() {
        val done = CountDownLatch(1)
        handler.post { close(); done.countDown() }
        if (!done.await(2, TimeUnit.SECONDS)) Log.w("EchoVideo", "HDR GPU renderer is slow to close")
        worker.quitSafely()
    }

    companion object {
        /**
         * Google Tensor only: that is where the overlay washes PQ out. Every other
         * phone never runs a line of this. [open] narrows it further to Mali GPUs.
         */
        val wanted: Boolean =
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && Build.SOC_MANUFACTURER == "Google"

        /** Null when this device's GPU cannot do it; the caller decodes straight to [output]. */
        fun open(
            output: Surface, width: Int, height: Int, limited: Boolean, onError: (String) -> Unit,
        ): HdrGpuRenderer? = try {
            HdrGpuRenderer(output, limited, onError).also { it.start(width, height) }
        } catch (e: Throwable) {
            Log.w("EchoVideo", "HDR GPU renderer unavailable: ${e.message}")
            null
        }

        private const val EGL_GL_COLORSPACE_KHR = 0x309D
        private const val EGL_COLOR_COMPONENT_TYPE_EXT = 0x3339
        private const val EGL_COLOR_COMPONENT_TYPE_FLOAT_EXT = 0x333B
        private const val EGL_GL_COLORSPACE_BT2020_PQ_EXT = 0x3340

        private const val VERTEX = """#version 300 es
uniform mat4 uTransform;
out vec2 vTex;
void main() {
    // The corners come from the index: a client-side vertex buffer is not kept
    // alive by Android's GL bindings, and the driver would read freed memory.
    vec2 corner = vec2(float(gl_VertexID & 1), float(gl_VertexID >> 1));
    gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
    vTex = (uTransform * vec4(corner, 0.0, 1.0)).xy;
}"""

        // BT.2020 non-constant-luminance, the matrix the host encodes with.
        private const val FRAGMENT = """#version 300 es
#extension GL_EXT_YUV_target : require
precision highp float;
uniform highp __samplerExternal2DY2YEXT uFrame;
uniform vec3 uOffset;
uniform vec2 uGain;
in vec2 vTex;
out vec4 color;
void main() {
    vec3 yuv = texture(uFrame, vTex).xyz - uOffset;
    float y = yuv.x * uGain.x;
    vec2 c = yuv.yz * uGain.y;
    color = vec4(clamp(vec3(
        y + 1.4746 * c.y,
        y - 0.16455 * c.x - 0.57135 * c.y,
        y + 1.8814 * c.x), 0.0, 1.0), 1.0);
}"""
    }
}
