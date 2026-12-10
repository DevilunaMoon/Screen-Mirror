package com.devilunamoon.screenmirror.protocol

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.io.DataInputStream
import java.io.DataOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder

object MirrorProtocol {
    const val DEFAULT_VIDEO_PORT = 9000
    const val DEFAULT_CONTROL_PORT = 9001
    const val DISCOVERY_UDP_PORT = 9876
    const val MDNS_SERVICE_TYPE = "_screenmirror._tcp."

    const val HANDSHAKE_ACCEPTED: Byte = 0x01
    const val HANDSHAKE_REJECTED: Byte = 0x00

    // Video packet types (Phone -> Laptop on TCP 9000)
    const val PACKET_SPS_PPS: Byte = 0x01
    const val PACKET_H264_NAL: Byte = 0x02
    const val PACKET_RESOLUTION_CHANGE: Byte = 0x03

    // Control event types (Laptop -> Phone on TCP 9001)
    const val EVENT_TOUCH: Byte = 0x01
    const val EVENT_KEY: Byte = 0x02
    const val EVENT_SYSTEM_ACTION: Byte = 0x03
    const val EVENT_CLIPBOARD_TEXT: Byte = 0x04

    // Actions
    const val ACTION_DOWN: Byte = 0
    const val ACTION_MOVE: Byte = 1
    const val ACTION_UP: Byte = 2

    // System Action IDs
    const val SYSTEM_BACK = 1
    const val SYSTEM_HOME = 2
    const val SYSTEM_RECENTS = 3

    /**
     * Parses `screenmirror://<lan_ip>:9000:9001:<pin>` QR code payloads.
     */
    fun parseQrUri(uri: String): DiscoveredHost? {
        val trimmed = uri.trim()
        if (!trimmed.startsWith("screenmirror://")) return null
        val body = trimmed.removePrefix("screenmirror://")
        val parts = body.split(":")
        if (parts.size != 4) return null
        val ip = parts[0].trim()
        val videoPort = parts[1].toIntOrNull() ?: return null
        val controlPort = parts[2].toIntOrNull() ?: return null
        val pin = parts[3].trim()
        if (ip.isEmpty() || pin.length != 4) return null
        return DiscoveredHost(
            name = ip,
            ip = ip,
            videoPort = videoPort,
            controlPort = controlPort,
            pin = pin,
            lastSeenMs = System.currentTimeMillis()
        )
    }

    /**
     * Writes `[u32 BE length][u8 type][payload]` strictly framed onto the TCP stream.
     */
    fun writeVideoPacket(out: DataOutputStream, type: Byte, payload: ByteArray, length: Int = payload.size) {
        out.writeInt(length)
        out.writeByte(type.toInt())
        out.write(payload, 0, length)
        out.flush()
    }

    /**
     * Writes a 4-byte resolution update packet (`0x03`, `[u16 BE width][u16 BE height]`).
     */
    fun writeResolutionUpdate(out: DataOutputStream, width: Int, height: Int) {
        val payload = ByteBuffer.allocate(4).order(ByteOrder.BIG_ENDIAN)
            .putShort(width.toShort())
            .putShort(height.toShort())
            .array()
        writeVideoPacket(out, PACKET_RESOLUTION_CHANGE, payload)
    }

    /**
     * Reads one 16-byte fixed control packet (plus optional UTF-8 tail for clipboard text).
     */
    fun readControlPacket(input: DataInputStream): ControlPacket {
        val header = ByteArray(16)
        input.readFully(header)
        val bb = ByteBuffer.wrap(header).order(ByteOrder.BIG_ENDIAN)
        val eventType = bb.get()
        val action = bb.get()
        val normX = bb.float
        val normY = bb.float
        val keycode = bb.int
        val reserved = bb.short.toInt() and 0xFFFF

        val clipboardText = if (eventType == EVENT_CLIPBOARD_TEXT && keycode in 1..65535) {
            val bytes = ByteArray(keycode)
            input.readFully(bytes)
            String(bytes, Charsets.UTF_8)
        } else {
            null
        }

        return ControlPacket(
            eventType = eventType,
            action = action,
            normX = normX.coerceIn(0f, 1f),
            normY = normY.coerceIn(0f, 1f),
            keycode = keycode,
            reserved = reserved,
            clipboardText = clipboardText
        )
    }
}

data class DiscoveredHost(
    val name: String,
    val ip: String,
    val videoPort: Int = MirrorProtocol.DEFAULT_VIDEO_PORT,
    val controlPort: Int = MirrorProtocol.DEFAULT_CONTROL_PORT,
    val pin: String,
    val lastSeenMs: Long = System.currentTimeMillis()
)

data class ControlPacket(
    val eventType: Byte,
    val action: Byte,
    val normX: Float,
    val normY: Float,
    val keycode: Int,
    val reserved: Int,
    val clipboardText: String? = null
)

sealed class MirrorState {
    data object Idle : MirrorState()
    data class Connecting(val host: DiscoveredHost) : MirrorState()
    data class Streaming(val host: DiscoveredHost) : MirrorState()
    data class Error(val message: String) : MirrorState()
}

/**
 * Process-wide reactive session state shared between MainActivity,
 * ScreenCaptureService, and RemoteControlService.
 */
object MirrorSessionState {
    private val _state = MutableStateFlow<MirrorState>(MirrorState.Idle)
    val state: StateFlow<MirrorState> = _state.asStateFlow()

    private val _activeHost = MutableStateFlow<DiscoveredHost?>(null)
    val activeHost: StateFlow<DiscoveredHost?> = _activeHost.asStateFlow()

    fun setConnecting(host: DiscoveredHost) {
        _state.value = MirrorState.Connecting(host)
    }

    fun setStreaming(host: DiscoveredHost) {
        _activeHost.value = host
        _state.value = MirrorState.Streaming(host)
    }

    fun setError(message: String) {
        _activeHost.value = null
        _state.value = MirrorState.Error(message)
    }

    fun setIdle() {
        _activeHost.value = null
        _state.value = MirrorState.Idle
    }
}

