package com.devilunamoon.screenmirror.capture

import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.content.res.Configuration
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.util.DisplayMetrics
import android.util.Log
import android.view.Surface
import android.view.WindowManager
import androidx.core.app.NotificationCompat
import com.devilunamoon.screenmirror.R
import com.devilunamoon.screenmirror.protocol.DiscoveredHost
import com.devilunamoon.screenmirror.protocol.MirrorProtocol
import com.devilunamoon.screenmirror.protocol.MirrorSessionState
import com.devilunamoon.screenmirror.ui.MainActivity
import java.io.BufferedOutputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import java.net.InetSocketAddress
import java.net.Socket
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.atomic.AtomicBoolean

class ScreenCaptureService : Service() {

    companion object {
        private const val TAG = "ScreenCaptureService"
        private const val CHANNEL_ID = "screen_mirror_capture"
        private const val NOTIFICATION_ID = 1001

        const val ACTION_START = "com.devilunamoon.screenmirror.action.START"
        const val ACTION_STOP = "com.devilunamoon.screenmirror.action.STOP"

        const val EXTRA_RESULT_CODE = "extra_result_code"
        const val EXTRA_RESULT_DATA = "extra_result_data"
        const val EXTRA_HOST_NAME = "extra_host_name"
        const val EXTRA_HOST_IP = "extra_host_ip"
        const val EXTRA_VIDEO_PORT = "extra_video_port"
        const val EXTRA_CONTROL_PORT = "extra_control_port"
        const val EXTRA_PIN = "extra_pin"

        private const val BITRATE_BPS = 2_500_000
        private const val FRAME_RATE = 60
        private const val I_FRAME_INTERVAL_SEC = 1
        private const val MAX_LONG_EDGE = 1280
        private const val SOCKET_SEND_BUFFER_BYTES = 65_536
    }

    private val running = AtomicBoolean(false)
    private val rotationPending = AtomicBoolean(false)

    private var mediaProjection: MediaProjection? = null
    private var virtualDisplay: VirtualDisplay? = null
    private var encoder: MediaCodec? = null
    private var inputSurface: Surface? = null
    private var socket: Socket? = null
    private var workerThread: Thread? = null

    private var activeWidth = 720
    private var activeHeight = 1280
    private var activeDpi = 320
    private var lastOrientation = Configuration.ORIENTATION_UNDEFINED

    private val projectionCallback = object : MediaProjection.Callback() {
        override fun onStop() {
            Log.i(TAG, "MediaProjection stopped by system")
            stopMirroringAndSelf()
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        createNotificationChannel()
        lastOrientation = resources.configuration.orientation
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                stopMirroringAndSelf()
                return START_NOT_STICKY
            }
            ACTION_START -> {
                val resultCode = intent.getIntExtra(EXTRA_RESULT_CODE, Activity.RESULT_CANCELED)
                val resultData: Intent? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    intent.getParcelableExtra(EXTRA_RESULT_DATA, Intent::class.java)
                } else {
                    @Suppress("DEPRECATION")
                    intent.getParcelableExtra(EXTRA_RESULT_DATA)
                }
                val ip = intent.getStringExtra(EXTRA_HOST_IP) ?: ""
                val pin = intent.getStringExtra(EXTRA_PIN) ?: ""
                val name = intent.getStringExtra(EXTRA_HOST_NAME) ?: ip
                val videoPort = intent.getIntExtra(EXTRA_VIDEO_PORT, MirrorProtocol.DEFAULT_VIDEO_PORT)
                val controlPort = intent.getIntExtra(EXTRA_CONTROL_PORT, MirrorProtocol.DEFAULT_CONTROL_PORT)

                if (resultCode != Activity.RESULT_OK || resultData == null || ip.isEmpty() || pin.length != 4) {
                    Log.w(TAG, "Invalid start parameters; aborting")
                    MirrorSessionState.setError("Invalid capture permission or host details")
                    stopSelf()
                    return START_NOT_STICKY
                }

                val host = DiscoveredHost(
                    name = name,
                    ip = ip,
                    videoPort = videoPort,
                    controlPort = controlPort,
                    pin = pin
                )

                // CRITICAL for Android 14/15+: startForeground() with MEDIA_PROJECTION type
                // MUST be called BEFORE obtaining MediaProjection!
                val notification = buildNotification("Mirroring to ${host.name} (${host.ip})")
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    startForeground(
                        NOTIFICATION_ID,
                        notification,
                        ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION
                    )
                } else {
                    startForeground(NOTIFICATION_ID, notification)
                }

                startSession(resultCode, resultData, host)
            }
        }
        return START_NOT_STICKY
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        if (running.get() && newConfig.orientation != lastOrientation) {
            lastOrientation = newConfig.orientation
            Log.i(TAG, "Orientation changed (${newConfig.orientation}); scheduling encoder reconfig")
            rotationPending.set(true)
        }
    }

    override fun onDestroy() {
        cleanupResources()
        super.onDestroy()
    }

    private fun startSession(resultCode: Int, resultData: Intent, host: DiscoveredHost) {
        if (running.getAndSet(true)) {
            cleanupResources()
            running.set(true)
        }

        MirrorSessionState.setConnecting(host)

        val projectionManager = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
        val projection = try {
            projectionManager.getMediaProjection(resultCode, resultData)
        } catch (e: Exception) {
            Log.e(TAG, "Failed to obtain MediaProjection: ${e.message}")
            MirrorSessionState.setError("Screen capture permission failed")
            stopMirroringAndSelf()
            return
        }

        if (projection == null) {
            MirrorSessionState.setError("Screen capture unavailable")
            stopMirroringAndSelf()
            return
        }

        projection.registerCallback(projectionCallback, Handler(Looper.getMainLooper()))
        mediaProjection = projection

        workerThread = Thread({
            runStreamingLoop(host, projection)
        }, "ScreenCaptureEncoder").apply { start() }
    }

    private fun runStreamingLoop(host: DiscoveredHost, projection: MediaProjection) {
        try {
            computeCaptureMetrics()

            val tcpSocket = Socket().apply {
                tcpNoDelay = true
                sendBufferSize = SOCKET_SEND_BUFFER_BYTES
                connect(InetSocketAddress(host.ip, host.videoPort), 5_000)
                soTimeout = 0
            }
            socket = tcpSocket

            val input = DataInputStream(tcpSocket.getInputStream())
            val output = DataOutputStream(BufferedOutputStream(tcpSocket.getOutputStream(), SOCKET_SEND_BUFFER_BYTES))

            // 1. Handshake: 4-byte ASCII PIN + u16 BE width + u16 BE height
            val handshake = ByteBuffer.allocate(8).order(ByteOrder.BIG_ENDIAN)
                .put(host.pin.toByteArray(Charsets.US_ASCII), 0, 4)
                .putShort(activeWidth.toShort())
                .putShort(activeHeight.toShort())
                .array()
            output.write(handshake)
            output.flush()

            val ack = input.readByte()
            if (ack != MirrorProtocol.HANDSHAKE_ACCEPTED) {
                Log.w(TAG, "Laptop rejected PIN handshake")
                MirrorSessionState.setError("Invalid PIN rejected by laptop")
                return
            }

            MirrorSessionState.setStreaming(host)
            Log.i(TAG, "Video handshake accepted by ${host.ip}:${host.videoPort} (${activeWidth}x${activeHeight})")

            // 2. Configure encoder + VirtualDisplay and stream NAL units
            setupEncoderAndDisplay(projection, activeWidth, activeHeight, activeDpi)

            val bufferInfo = MediaCodec.BufferInfo()
            var cachedSpsPps: ByteArray? = null

            while (running.get()) {
                if (rotationPending.compareAndSet(true, false)) {
                    computeCaptureMetrics()
                    Log.i(TAG, "Rebuilding encoder & VirtualDisplay for ${activeWidth}x${activeHeight}")
                    releaseEncoderAndDisplay()
                    cachedSpsPps = null
                    MirrorProtocol.writeResolutionUpdate(output, activeWidth, activeHeight)
                    setupEncoderAndDisplay(projection, activeWidth, activeHeight, activeDpi)
                }

                val codec = encoder ?: break
                val outIndex = codec.dequeueOutputBuffer(bufferInfo, 10_000)
                when {
                    outIndex >= 0 -> {
                        val outBuf = codec.getOutputBuffer(outIndex)
                        if (outBuf != null && bufferInfo.size > 0) {
                            outBuf.position(bufferInfo.offset)
                            outBuf.limit(bufferInfo.offset + bufferInfo.size)
                            val data = ByteArray(bufferInfo.size)
                            outBuf.get(data)

                            val isConfig = (bufferInfo.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                            val isKeyFrame = (bufferInfo.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0

                            if (isConfig) {
                                cachedSpsPps = data
                                MirrorProtocol.writeVideoPacket(output, MirrorProtocol.PACKET_SPS_PPS, data)
                            } else {
                                if (isKeyFrame) {
                                    cachedSpsPps?.let { sps ->
                                        MirrorProtocol.writeVideoPacket(output, MirrorProtocol.PACKET_SPS_PPS, sps)
                                    }
                                }
                                MirrorProtocol.writeVideoPacket(output, MirrorProtocol.PACKET_H264_NAL, data)
                            }
                        }
                        codec.releaseOutputBuffer(outIndex, false)
                    }
                    outIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> {
                        val fmt = codec.outputFormat
                        val csd0 = fmt.getByteBuffer("csd-0")
                        val csd1 = fmt.getByteBuffer("csd-1")
                        if (csd0 != null) {
                            val b0 = ByteArray(csd0.remaining()).also { csd0.duplicate().get(it) }
                            val b1 = if (csd1 != null) {
                                ByteArray(csd1.remaining()).also { csd1.duplicate().get(it) }
                            } else {
                                ByteArray(0)
                            }
                            val combined = b0 + b1
                            if (combined.isNotEmpty()) {
                                cachedSpsPps = combined
                                MirrorProtocol.writeVideoPacket(output, MirrorProtocol.PACKET_SPS_PPS, combined)
                            }
                        }
                    }
                }
            }
        } catch (e: Exception) {
            if (running.get()) {
                Log.w(TAG, "Streaming interrupted: ${e.message}")
                MirrorSessionState.setError("Disconnected: ${e.message ?: "connection closed"}")
            }
        } finally {
            stopMirroringAndSelf()
        }
    }

    private fun computeCaptureMetrics() {
        val wm = getSystemService(Context.WINDOW_SERVICE) as WindowManager
        val rawW: Int
        val rawH: Int
        val dpi: Int

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val bounds = wm.currentWindowMetrics.bounds
            rawW = bounds.width()
            rawH = bounds.height()
            dpi = resources.displayMetrics.densityDpi
        } else {
            val dm = DisplayMetrics()
            @Suppress("DEPRECATION")
            wm.defaultDisplay.getRealMetrics(dm)
            rawW = dm.widthPixels
            rawH = dm.heightPixels
            dpi = dm.densityDpi
        }

        val longEdge = maxOf(rawW, rawH)
        val scale = if (longEdge > MAX_LONG_EDGE) {
            MAX_LONG_EDGE.toFloat() / longEdge.toFloat()
        } else {
            1.0f
        }

        // Round to nearest multiple of 16 to preserve exact phone aspect ratio
        // (e.g., 1080x2460 -> 560x1280) while cutting H.264 encode/decode CPU load by >55%
        activeWidth = (Math.round((rawW * scale) / 16.0f) * 16).coerceAtLeast(256)
        activeHeight = (Math.round((rawH * scale) / 16.0f) * 16).coerceAtLeast(256)
        activeDpi = dpi.coerceIn(160, 640)
    }

    private fun setupEncoderAndDisplay(
        projection: MediaProjection,
        width: Int,
        height: Int,
        dpi: Int
    ) {
        val format = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, width, height).apply {
            setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
            setInteger(MediaFormat.KEY_BIT_RATE, BITRATE_BPS)
            setInteger(MediaFormat.KEY_FRAME_RATE, FRAME_RATE)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, I_FRAME_INTERVAL_SEC)
            setInteger(MediaFormat.KEY_BITRATE_MODE, MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR)
            setInteger(MediaFormat.KEY_PRIORITY, 0) // Realtime priority
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                setInteger(MediaFormat.KEY_LATENCY, 1)
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
        }

        val codec = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        codec.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
        val surface = codec.createInputSurface()
        codec.start()

        val display = projection.createVirtualDisplay(
            "ScreenMirrorDisplay",
            width,
            height,
            dpi,
            DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
            surface,
            null,
            null
        )

        encoder = codec
        inputSurface = surface
        virtualDisplay = display
    }

    private fun releaseEncoderAndDisplay() {
        try {
            virtualDisplay?.release()
        } catch (_: Exception) {
        }
        virtualDisplay = null

        try {
            encoder?.stop()
        } catch (_: Exception) {
        }
        try {
            encoder?.release()
        } catch (_: Exception) {
        }
        encoder = null

        try {
            inputSurface?.release()
        } catch (_: Exception) {
        }
        inputSurface = null
    }

    private fun cleanupResources() {
        running.set(false)
        try {
            socket?.close()
        } catch (_: Exception) {
        }
        socket = null

        releaseEncoderAndDisplay()

        try {
            mediaProjection?.unregisterCallback(projectionCallback)
            mediaProjection?.stop()
        } catch (_: Exception) {
        }
        mediaProjection = null
    }

    private fun stopMirroringAndSelf() {
        val wasStreaming = MirrorSessionState.state.value !is com.devilunamoon.screenmirror.protocol.MirrorState.Error
        cleanupResources()
        if (wasStreaming) {
            MirrorSessionState.setIdle()
        }
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    private fun createNotificationChannel() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val channel = NotificationChannel(
                CHANNEL_ID,
                "Screen Mirroring",
                NotificationManager.IMPORTANCE_LOW
            ).apply {
                description = "Active wireless screen mirroring session"
            }
            val nm = getSystemService(NotificationManager::class.java)
            nm.createNotificationChannel(channel)
        }
    }

    private fun buildNotification(text: String): Notification {
        val openIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )
        val stopIntent = PendingIntent.getService(
            this,
            1,
            Intent(this, ScreenCaptureService::class.java).apply { action = ACTION_STOP },
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )
        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_launcher)
            .setContentTitle(getString(R.string.app_name))
            .setContentText(text)
            .setOngoing(true)
            .setContentIntent(openIntent)
            .addAction(0, getString(R.string.btn_stop_mirroring), stopIntent)
            .build()
    }
}

