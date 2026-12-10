package com.devilunamoon.screenmirror.ui

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import android.view.View
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import androidx.recyclerview.widget.LinearLayoutManager
import com.devilunamoon.screenmirror.R
import com.devilunamoon.screenmirror.capture.ScreenCaptureService
import com.devilunamoon.screenmirror.control.RemoteControlService
import com.devilunamoon.screenmirror.databinding.ActivityMainBinding
import com.devilunamoon.screenmirror.discovery.HostDiscoveryManager
import com.devilunamoon.screenmirror.protocol.DiscoveredHost
import com.devilunamoon.screenmirror.protocol.MirrorProtocol
import com.devilunamoon.screenmirror.protocol.MirrorSessionState
import com.devilunamoon.screenmirror.protocol.MirrorState
import com.devilunamoon.screenmirror.updater.AppUpdater
import com.devilunamoon.screenmirror.updater.ReleaseUpdate
import com.google.android.material.dialog.MaterialAlertDialogBuilder
import com.google.android.material.progressindicator.LinearProgressIndicator
import com.journeyapps.barcodescanner.ScanContract
import com.journeyapps.barcodescanner.ScanOptions
import kotlinx.coroutines.launch
import java.io.File

class MainActivity : AppCompatActivity() {

    private lateinit var binding: ActivityMainBinding
    private lateinit var discoveryManager: HostDiscoveryManager
    private lateinit var hostAdapter: HostAdapter

    private var pendingHost: DiscoveredHost? = null
    private var pendingUpdateApk: File? = null
    private var checkedUpdateThisSession = false

    private val notificationPermissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { _ ->
        pendingHost?.let { requestScreenCapture(it) }
    }

    private val screenCaptureLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult()
    ) { result ->
        val host = pendingHost
        pendingHost = null
        if (result.resultCode == Activity.RESULT_OK && result.data != null && host != null) {
            startCaptureService(result.resultCode, result.data!!, host)
        } else {
            Toast.makeText(this, "Screen capture permission cancelled", Toast.LENGTH_SHORT).show()
        }
    }

    private val qrScanLauncher = registerForActivityResult(ScanContract()) { result ->
        val contents = result.contents ?: return@registerForActivityResult
        val parsed = MirrorProtocol.parseQrUri(contents)
        if (parsed != null) {
            binding.edtIp.setText(parsed.ip)
            binding.edtPin.setText(parsed.pin)
            initiateConnect(parsed)
        } else {
            Toast.makeText(this, "Invalid Screen Mirror QR code", Toast.LENGTH_SHORT).show()
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        binding = ActivityMainBinding.inflate(layoutInflater)
        setContentView(binding.root)

        discoveryManager = HostDiscoveryManager(this)
        hostAdapter = HostAdapter { host -> initiateConnect(host) }

        binding.rvHosts.layoutManager = LinearLayoutManager(this)
        binding.rvHosts.adapter = hostAdapter

        binding.btnEnableAccessibility.setOnClickListener {
            startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))
        }

        binding.btnStopMirroring.setOnClickListener {
            val stopIntent = Intent(this, ScreenCaptureService::class.java).apply {
                action = ScreenCaptureService.ACTION_STOP
            }
            startService(stopIntent)
        }

        binding.btnScanQr.setOnClickListener {
            val options = ScanOptions().apply {
                setDesiredBarcodeFormats(ScanOptions.QR_CODE)
                setPrompt("Scan the QR code on your Windows laptop")
                setBeepEnabled(false)
                setOrientationLocked(false)
            }
            qrScanLauncher.launch(options)
        }

        binding.btnManualConnect.setOnClickListener {
            val ip = binding.edtIp.text?.toString()?.trim().orEmpty()
            val pin = binding.edtPin.text?.toString()?.trim().orEmpty()
            if (ip.isEmpty() || pin.length != 4) {
                Toast.makeText(this, "Enter a valid Laptop IP and 4-digit PIN", Toast.LENGTH_SHORT).show()
                return@setOnClickListener
            }
            initiateConnect(
                DiscoveredHost(
                    name = ip,
                    ip = ip,
                    videoPort = MirrorProtocol.DEFAULT_VIDEO_PORT,
                    controlPort = MirrorProtocol.DEFAULT_CONTROL_PORT,
                    pin = pin
                )
            )
        }

        observeState()
        checkForAppUpdate()
    }

    override fun onStart() {
        super.onStart()
        discoveryManager.start()
    }

    override fun onResume() {
        super.onResume()
        updateAccessibilityBadge()
        pendingUpdateApk?.let { apk ->
            if (apk.exists() && (Build.VERSION.SDK_INT < Build.VERSION_CODES.O || packageManager.canRequestPackageInstalls())) {
                pendingUpdateApk = null
                AppUpdater.launchApkInstaller(this, apk)
            }
        }
    }

    override fun onStop() {
        discoveryManager.stop()
        super.onStop()
    }

    private fun observeState() {
        lifecycleScope.launch {
            repeatOnLifecycle(Lifecycle.State.STARTED) {
                launch {
                    discoveryManager.hosts.collect { hosts ->
                        hostAdapter.submitList(hosts)
                        binding.txtEmptyDiscovered.visibility =
                            if (hosts.isEmpty()) View.VISIBLE else View.GONE
                    }
                }
                launch {
                    MirrorSessionState.state.collect { state ->
                        when (state) {
                            is MirrorState.Idle -> {
                                binding.txtSessionStatus.text = getString(R.string.status_ready)
                                binding.txtSessionDetail.text = "Select a laptop below or scan its QR code."
                                binding.btnStopMirroring.visibility = View.GONE
                            }
                            is MirrorState.Connecting -> {
                                binding.txtSessionStatus.text = getString(R.string.status_connecting)
                                binding.txtSessionDetail.text = "${state.host.name} (${state.host.ip})"
                                binding.btnStopMirroring.visibility = View.VISIBLE
                            }
                            is MirrorState.Streaming -> {
                                binding.txtSessionStatus.text = getString(R.string.status_mirroring)
                                binding.txtSessionDetail.text = "Connected to ${state.host.name} (${state.host.ip})"
                                binding.btnStopMirroring.visibility = View.VISIBLE
                            }
                            is MirrorState.Error -> {
                                binding.txtSessionStatus.text = "Connection Error"
                                binding.txtSessionDetail.text = state.message
                                binding.btnStopMirroring.visibility = View.GONE
                            }
                        }
                    }
                }
            }
        }
    }

    private fun updateAccessibilityBadge() {
        val enabled = RemoteControlService.isRunning || isAccessibilityServiceEnabled()
        if (enabled) {
            binding.txtAccessibilityBadge.text = getString(R.string.remote_enabled)
            binding.txtAccessibilityBadge.setTextColor(ContextCompat.getColor(this, R.color.status_ok))
            binding.btnEnableAccessibility.visibility = View.GONE
        } else {
            binding.txtAccessibilityBadge.text = getString(R.string.remote_disabled)
            binding.txtAccessibilityBadge.setTextColor(ContextCompat.getColor(this, R.color.status_warn))
            binding.btnEnableAccessibility.visibility = View.VISIBLE
        }
    }

    private fun isAccessibilityServiceEnabled(): Boolean {
        val expected = "$packageName/${RemoteControlService::class.java.name}"
        val enabledServices = Settings.Secure.getString(
            contentResolver,
            Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES
        ) ?: return false
        return enabledServices.split(':').any { it.equals(expected, ignoreCase = true) }
    }

    private fun initiateConnect(host: DiscoveredHost) {
        pendingHost = host
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            notificationPermissionLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
            return
        }
        requestScreenCapture(host)
    }

    private fun requestScreenCapture(host: DiscoveredHost) {
        pendingHost = host
        val projectionManager =
            getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
        screenCaptureLauncher.launch(projectionManager.createScreenCaptureIntent())
    }

    private fun startCaptureService(resultCode: Int, data: Intent, host: DiscoveredHost) {
        val intent = Intent(this, ScreenCaptureService::class.java).apply {
            action = ScreenCaptureService.ACTION_START
            putExtra(ScreenCaptureService.EXTRA_RESULT_CODE, resultCode)
            putExtra(ScreenCaptureService.EXTRA_RESULT_DATA, data)
            putExtra(ScreenCaptureService.EXTRA_HOST_NAME, host.name)
            putExtra(ScreenCaptureService.EXTRA_HOST_IP, host.ip)
            putExtra(ScreenCaptureService.EXTRA_VIDEO_PORT, host.videoPort)
            putExtra(ScreenCaptureService.EXTRA_CONTROL_PORT, host.controlPort)
            putExtra(ScreenCaptureService.EXTRA_PIN, host.pin)
        }
        ContextCompat.startForegroundService(this, intent)
    }

    private fun checkForAppUpdate() {
        if (checkedUpdateThisSession) return
        checkedUpdateThisSession = true
        lifecycleScope.launch {
            val update = AppUpdater.checkForUpdate() ?: return@launch
            if (!isFinishing && !isDestroyed) {
                showUpdateAvailableDialog(update)
            }
        }
    }

    private fun showUpdateAvailableDialog(update: ReleaseUpdate) {
        MaterialAlertDialogBuilder(this)
            .setTitle("New Version Available (${update.versionTag})")
            .setMessage("A newer version of Screen Mirror is ready to install. Your settings and Accessibility permissions will be preserved.")
            .setNegativeButton("Later", null)
            .setPositiveButton("Update Now") { _, _ ->
                downloadAndInstallUpdate(update)
            }
            .show()
    }

    private fun downloadAndInstallUpdate(update: ReleaseUpdate) {
        val pad = (24 * resources.displayMetrics.density).toInt()
        val progressBar = LinearProgressIndicator(this).apply {
            isIndeterminate = true
            max = 100
        }
        val statusText = TextView(this).apply {
            text = "Downloading ${update.versionTag}…"
            setPadding(0, 0, 0, pad / 2)
        }
        val container = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(pad, pad / 2, pad, pad / 2)
            addView(statusText)
            addView(progressBar)
        }

        val progressDialog = MaterialAlertDialogBuilder(this)
            .setTitle("Updating Screen Mirror")
            .setView(container)
            .setCancelable(false)
            .show()

        lifecycleScope.launch {
            try {
                val apkFile = AppUpdater.downloadApk(this@MainActivity, update.downloadUrl) { pct ->
                    progressBar.isIndeterminate = false
                    progressBar.setProgressCompat(pct, true)
                    statusText.text = "Downloading ${update.versionTag}… $pct%"
                }
                progressDialog.dismiss()
                val launched = AppUpdater.launchApkInstaller(this@MainActivity, apkFile)
                if (!launched) {
                    pendingUpdateApk = apkFile
                    Toast.makeText(
                        this@MainActivity,
                        "Allow 'Install unknown apps' for Screen Mirror to finish updating",
                        Toast.LENGTH_LONG
                    ).show()
                }
            } catch (e: Exception) {
                progressDialog.dismiss()
                Toast.makeText(
                    this@MainActivity,
                    "Update failed: ${e.message}",
                    Toast.LENGTH_LONG
                ).show()
            }
        }
    }
}

