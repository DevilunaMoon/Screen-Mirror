package com.devilunamoon.screenmirror.control

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.Path
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.DisplayMetrics
import android.util.Log
import android.view.KeyEvent
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import com.devilunamoon.screenmirror.protocol.ControlPacket
import com.devilunamoon.screenmirror.protocol.DiscoveredHost
import com.devilunamoon.screenmirror.protocol.MirrorProtocol
import com.devilunamoon.screenmirror.protocol.MirrorSessionState
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import java.io.DataInputStream
import java.io.DataOutputStream
import java.net.InetSocketAddress
import java.net.Socket

class RemoteControlService : AccessibilityService() {

    companion object {
        private const val TAG = "RemoteControlService"

        @Volatile
        var isRunning: Boolean = false
            private set
    }

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val mainHandler = Handler(Looper.getMainLooper())
    private var controlJob: Job? = null
    private var activeSocket: Socket? = null

    // Touch gesture tracking for smooth Down -> Move -> Up injection
    private val touchLock = Any()
    private val strokePoints = mutableListOf<Pair<Float, Float>>()
    private var strokeStartTimeMs = 0L

    override fun onServiceConnected() {
        super.onServiceConnected()
        isRunning = true
        Log.i(TAG, "RemoteControlService connected")

        scope.launch {
            MirrorSessionState.activeHost.collectLatest { host ->
                stopControlClient()
                if (host != null) {
                    startControlClient(host)
                }
            }
        }
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        // Not needed for gesture injection; window focus is queried on demand
    }

    override fun onInterrupt() {
        stopControlClient()
    }

    override fun onDestroy() {
        isRunning = false
        stopControlClient()
        scope.cancel()
        super.onDestroy()
    }

    private fun startControlClient(host: DiscoveredHost) {
        controlJob = scope.launch {
            var socket: Socket? = null
            try {
                socket = Socket().apply {
                    tcpNoDelay = true
                    connect(InetSocketAddress(host.ip, host.controlPort), 5_000)
                }
                activeSocket = socket

                val out = DataOutputStream(socket.getOutputStream())
                val input = DataInputStream(socket.getInputStream())

                // 4-byte ASCII PIN handshake
                out.write(host.pin.toByteArray(Charsets.US_ASCII), 0, 4)
                out.flush()

                val ack = input.readByte()
                if (ack != MirrorProtocol.HANDSHAKE_ACCEPTED) {
                    Log.w(TAG, "Control channel handshake rejected by ${host.ip}")
                    return@launch
                }

                Log.i(TAG, "Control channel connected to ${host.ip}:${host.controlPort}")

                while (isActive) {
                    val pkt = MirrorProtocol.readControlPacket(input)
                    handleControlPacket(pkt)
                }
            } catch (e: Exception) {
                Log.i(TAG, "Control channel ended: ${e.message}")
            } finally {
                try {
                    socket?.close()
                } catch (_: Exception) {
                }
                if (activeSocket === socket) {
                    activeSocket = null
                }
            }
        }
    }

    private fun stopControlClient() {
        controlJob?.cancel()
        controlJob = null
        try {
            activeSocket?.close()
        } catch (_: Exception) {
        }
        activeSocket = null
    }

    private fun getScreenBounds(): Pair<Int, Int> {
        val wm = getSystemService(Context.WINDOW_SERVICE) as WindowManager
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val b = wm.currentWindowMetrics.bounds
            b.width() to b.height()
        } else {
            val dm = DisplayMetrics()
            @Suppress("DEPRECATION")
            wm.defaultDisplay.getRealMetrics(dm)
            dm.widthPixels to dm.heightPixels
        }
    }

    private fun handleControlPacket(pkt: ControlPacket) {
        when (pkt.eventType) {
            MirrorProtocol.EVENT_TOUCH -> handleTouch(pkt)
            MirrorProtocol.EVENT_SYSTEM_ACTION -> handleSystemAction(pkt.keycode)
            MirrorProtocol.EVENT_KEY -> {
                if (pkt.action == MirrorProtocol.ACTION_DOWN) {
                    mainHandler.post { handleKeyEvent(pkt.keycode) }
                }
            }
            MirrorProtocol.EVENT_CLIPBOARD_TEXT -> {
                val text = pkt.clipboardText
                if (!text.isNullOrEmpty()) {
                    mainHandler.post { handleClipboardText(text) }
                }
            }
        }
    }

    private fun handleTouch(pkt: ControlPacket) {
        val (screenW, screenH) = getScreenBounds()
        val px = (pkt.normX * (screenW - 1)).coerceIn(0f, (screenW - 1).toFloat())
        val py = (pkt.normY * (screenH - 1)).coerceIn(0f, (screenH - 1).toFloat())

        synchronized(touchLock) {
            when (pkt.action) {
                MirrorProtocol.ACTION_DOWN -> {
                    strokePoints.clear()
                    strokePoints.add(px to py)
                    strokeStartTimeMs = System.currentTimeMillis()
                }
                MirrorProtocol.ACTION_MOVE -> {
                    if (strokePoints.isEmpty()) {
                        strokeStartTimeMs = System.currentTimeMillis()
                    }
                    strokePoints.add(px to py)
                }
                MirrorProtocol.ACTION_UP -> {
                    if (strokePoints.isEmpty()) {
                        strokePoints.add(px to py)
                    } else {
                        strokePoints.add(px to py)
                    }
                    val pts = strokePoints.toList()
                    val durationMs = (System.currentTimeMillis() - strokeStartTimeMs).coerceIn(25L, 1200L)
                    strokePoints.clear()
                    mainHandler.post { dispatchPathGesture(pts, durationMs) }
                }
            }
        }
    }

    private fun dispatchPathGesture(points: List<Pair<Float, Float>>, durationMs: Long) {
        if (points.isEmpty()) return
        val path = Path().apply {
            moveTo(points.first().first, points.first().second)
            for (i in 1 until points.size) {
                lineTo(points[i].first, points[i].second)
            }
        }
        val stroke = GestureDescription.StrokeDescription(path, 0L, durationMs)
        val gesture = GestureDescription.Builder().addStroke(stroke).build()
        dispatchGesture(gesture, null, null)
    }

    private fun handleSystemAction(actionId: Int) {
        val globalAction = when (actionId) {
            MirrorProtocol.SYSTEM_BACK -> GLOBAL_ACTION_BACK
            MirrorProtocol.SYSTEM_HOME -> GLOBAL_ACTION_HOME
            MirrorProtocol.SYSTEM_RECENTS -> GLOBAL_ACTION_RECENTS
            else -> return
        }
        performGlobalAction(globalAction)
    }

    private fun handleKeyEvent(androidKeyCode: Int) {
        val focused = findFocus(AccessibilityNodeInfo.FOCUS_INPUT) ?: return
        try {
            val currentText = focused.text?.toString() ?: ""
            when (androidKeyCode) {
                KeyEvent.KEYCODE_DEL -> {
                    if (currentText.isNotEmpty()) {
                        setNodeText(focused, currentText.dropLast(1))
                    }
                }
                KeyEvent.KEYCODE_ENTER -> {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        focused.performAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_IME_ENTER.id)
                    } else {
                        setNodeText(focused, currentText + "\n")
                    }
                }
                else -> {
                    val ch = keyCodeToChar(androidKeyCode)
                    if (ch != null) {
                        setNodeText(focused, currentText + ch)
                    }
                }
            }
        } finally {
            @Suppress("DEPRECATION")
            focused.recycle()
        }
    }

    private fun handleClipboardText(text: String) {
        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        cm.setPrimaryClip(ClipData.newPlainText("ScreenMirror", text))

        val focused = findFocus(AccessibilityNodeInfo.FOCUS_INPUT) ?: return
        try {
            if (!focused.performAction(AccessibilityNodeInfo.ACTION_PASTE)) {
                val existing = focused.text?.toString() ?: ""
                setNodeText(focused, existing + text)
            }
        } finally {
            @Suppress("DEPRECATION")
            focused.recycle()
        }
    }

    private fun setNodeText(node: AccessibilityNodeInfo, text: String) {
        val args = Bundle().apply {
            putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text)
        }
        node.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)
    }

    private fun keyCodeToChar(code: Int): Char? {
        return when (code) {
            in KeyEvent.KEYCODE_0..KeyEvent.KEYCODE_9 -> ('0'.code + (code - KeyEvent.KEYCODE_0)).toChar()
            in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z -> ('a'.code + (code - KeyEvent.KEYCODE_A)).toChar()
            KeyEvent.KEYCODE_SPACE -> ' '
            KeyEvent.KEYCODE_COMMA -> ','
            KeyEvent.KEYCODE_PERIOD -> '.'
            KeyEvent.KEYCODE_MINUS -> '-'
            KeyEvent.KEYCODE_EQUALS -> '='
            KeyEvent.KEYCODE_LEFT_BRACKET -> '['
            KeyEvent.KEYCODE_RIGHT_BRACKET -> ']'
            KeyEvent.KEYCODE_BACKSLASH -> '\\'
            KeyEvent.KEYCODE_SEMICOLON -> ';'
            KeyEvent.KEYCODE_APOSTROPHE -> '\''
            KeyEvent.KEYCODE_SLASH -> '/'
            else -> null
        }
    }
}

