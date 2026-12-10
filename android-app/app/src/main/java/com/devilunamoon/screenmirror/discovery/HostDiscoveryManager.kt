package com.devilunamoon.screenmirror.discovery

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.util.Log
import com.devilunamoon.screenmirror.protocol.DiscoveredHost
import com.devilunamoon.screenmirror.protocol.MirrorProtocol
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import org.json.JSONObject
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetSocketAddress
import java.util.concurrent.ConcurrentHashMap

/**
 * Discovers Screen Mirror desktop receivers simultaneously via:
 * 1. Android NsdManager (`_screenmirror._tcp.`)
 * 2. UDP broadcast beacon listener on port 9876
 */
class HostDiscoveryManager(private val context: Context) {
    private val tag = "HostDiscovery"
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val nsdManager = context.getSystemService(Context.NSD_SERVICE) as NsdManager
    private val hostsByIp = ConcurrentHashMap<String, DiscoveredHost>()

    private val _hosts = MutableStateFlow<List<DiscoveredHost>>(emptyList())
    val hosts: StateFlow<List<DiscoveredHost>> = _hosts.asStateFlow()

    private var multicastLock: WifiManager.MulticastLock? = null
    private var udpSocket: DatagramSocket? = null
    private var udpJob: Job? = null
    private var pruneJob: Job? = null
    private var nsdListener: NsdManager.DiscoveryListener? = null
    private var started = false

    fun start() {
        if (started) return
        started = true
        acquireMulticastLock()
        startUdpListener()
        startNsdDiscovery()
        startPruneLoop()
    }

    fun stop() {
        if (!started) return
        started = false
        stopNsdDiscovery()
        udpJob?.cancel()
        pruneJob?.cancel()
        try {
            udpSocket?.close()
        } catch (_: Exception) {
        }
        udpSocket = null
        releaseMulticastLock()
    }

    private fun acquireMulticastLock() {
        try {
            val wifi = context.applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
            multicastLock = wifi?.createMulticastLock("ScreenMirrorDiscovery")?.apply {
                setReferenceCounted(false)
                acquire()
            }
        } catch (e: Exception) {
            Log.w(tag, "Could not acquire Wi-Fi multicast lock: ${e.message}")
        }
    }

    private fun releaseMulticastLock() {
        try {
            if (multicastLock?.isHeld == true) {
                multicastLock?.release()
            }
        } catch (_: Exception) {
        }
        multicastLock = null
    }

    private fun upsertHost(host: DiscoveredHost) {
        hostsByIp[host.ip] = host.copy(lastSeenMs = System.currentTimeMillis())
        publishHosts()
    }

    private fun publishHosts() {
        _hosts.value = hostsByIp.values.sortedBy { it.name.lowercase() }
    }

    private fun startPruneLoop() {
        pruneJob = scope.launch {
            while (isActive) {
                delay(3_000)
                val cutoff = System.currentTimeMillis() - 8_000
                var removed = false
                val it = hostsByIp.entries.iterator()
                while (it.hasNext()) {
                    if (it.next().value.lastSeenMs < cutoff) {
                        it.remove()
                        removed = true
                    }
                }
                if (removed) publishHosts()
            }
        }
    }

    private fun startUdpListener() {
        udpJob = scope.launch {
            try {
                val sock = DatagramSocket(null).apply {
                    reuseAddress = true
                    broadcast = true
                    bind(InetSocketAddress(MirrorProtocol.DISCOVERY_UDP_PORT))
                }
                udpSocket = sock
                val buf = ByteArray(1024)
                val packet = DatagramPacket(buf, buf.size)
                Log.i(tag, "Listening for UDP discovery beacons on port ${MirrorProtocol.DISCOVERY_UDP_PORT}")

                while (isActive) {
                    sock.receive(packet)
                    val senderIp = packet.address?.hostAddress ?: continue
                    val jsonStr = String(packet.data, packet.offset, packet.length, Charsets.UTF_8)
                    runCatching {
                        val obj = JSONObject(jsonStr)
                        val name = obj.optString("name", senderIp)
                        val videoPort = obj.optInt("video_port", MirrorProtocol.DEFAULT_VIDEO_PORT)
                        val controlPort = obj.optInt("control_port", MirrorProtocol.DEFAULT_CONTROL_PORT)
                        val pin = obj.optString("pin", "")
                        if (pin.length == 4) {
                            upsertHost(
                                DiscoveredHost(
                                    name = name,
                                    ip = senderIp,
                                    videoPort = videoPort,
                                    controlPort = controlPort,
                                    pin = pin
                                )
                            )
                        }
                    }
                }
            } catch (e: Exception) {
                if (started) {
                    Log.w(tag, "UDP discovery stopped: ${e.message}")
                }
            }
        }
    }

    private fun startNsdDiscovery() {
        val listener = object : NsdManager.DiscoveryListener {
            override fun onDiscoveryStarted(regType: String) {
                Log.i(tag, "NSD discovery started for $regType")
            }

            override fun onServiceFound(serviceInfo: NsdServiceInfo) {
                if (!serviceInfo.serviceType.contains("_screenmirror._tcp")) return
                try {
                    @Suppress("DEPRECATION")
                    nsdManager.resolveService(serviceInfo, object : NsdManager.ResolveListener {
                        override fun onResolveFailed(info: NsdServiceInfo, errorCode: Int) {
                            Log.d(tag, "NSD resolve failed ($errorCode) for ${info.serviceName}")
                        }

                        override fun onServiceResolved(info: NsdServiceInfo) {
                            val ip = info.host?.hostAddress ?: return
                            val attrs = info.attributes
                            val pin = attrs["pin"]?.toString(Charsets.UTF_8) ?: return
                            if (pin.length != 4) return
                            val name = attrs["name"]?.toString(Charsets.UTF_8) ?: info.serviceName
                            val videoPort = attrs["video_port"]?.toString(Charsets.UTF_8)?.toIntOrNull()
                                ?: info.port.takeIf { it > 0 }
                                ?: MirrorProtocol.DEFAULT_VIDEO_PORT
                            val controlPort = attrs["control_port"]?.toString(Charsets.UTF_8)?.toIntOrNull()
                                ?: MirrorProtocol.DEFAULT_CONTROL_PORT

                            upsertHost(
                                DiscoveredHost(
                                    name = name,
                                    ip = ip,
                                    videoPort = videoPort,
                                    controlPort = controlPort,
                                    pin = pin
                                )
                            )
                        }
                    })
                } catch (e: Exception) {
                    Log.d(tag, "NSD resolve exception: ${e.message}")
                }
            }

            override fun onServiceLost(serviceInfo: NsdServiceInfo) {
                Log.d(tag, "NSD service lost: ${serviceInfo.serviceName}")
            }

            override fun onDiscoveryStopped(serviceType: String) {}
            override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {
                Log.w(tag, "NSD start failed: $errorCode")
            }

            override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {}
        }

        nsdListener = listener
        try {
            nsdManager.discoverServices(
                MirrorProtocol.MDNS_SERVICE_TYPE,
                NsdManager.PROTOCOL_DNS_SD,
                listener
            )
        } catch (e: Exception) {
            Log.w(tag, "Could not start NSD discovery: ${e.message}")
        }
    }

    private fun stopNsdDiscovery() {
        nsdListener?.let {
            try {
                nsdManager.stopServiceDiscovery(it)
            } catch (_: Exception) {
            }
        }
        nsdListener = null
    }
}

