package com.buadive.phone

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.graphics.Typeface
import android.os.Bundle
import android.view.View
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts.RequestPermission
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.ReaderException
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import java.util.concurrent.Executors

/** Reads the pairing code on the Mac's screen and returns its text. */
class ScanActivity : ComponentActivity() {
    private val worker = Executors.newSingleThreadExecutor()
    private val reader = QRCodeReader()
    private lateinit var hint: TextView
    private var started = false

    private val askCamera = registerForActivityResult(RequestPermission()) { granted ->
        if (granted) start() else showDenied()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge(SystemBarStyle.dark(Color.TRANSPARENT), SystemBarStyle.dark(Color.TRANSPARENT))
        setContentView(R.layout.scan)
        hint = findViewById(R.id.hint)
        hint.typeface = Typeface.createFromAsset(assets, "Inter-Regular.ttf")
        ViewCompat.setOnApplyWindowInsetsListener(findViewById(R.id.panel)) { view, insets ->
            val edges = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
            view.setPadding(edges.left, 0, edges.right, edges.bottom)
            insets
        }
        findViewById<View>(R.id.cancel).setOnClickListener { finish() }
        findViewById<View>(R.id.settings).setOnClickListener { startActivity(appSettings(this)) }
        if (savedInstanceState == null && !hasCamera()) askCamera.launch(Manifest.permission.CAMERA)
    }

    override fun onStart() {
        super.onStart()
        if (hasCamera()) start()
    }

    override fun onDestroy() {
        super.onDestroy()
        worker.shutdown()
    }

    private fun hasCamera() = checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED

    private fun showDenied() {
        hint.setText(R.string.camera_denied)
        findViewById<View>(R.id.settings).visibility = View.VISIBLE
    }

    private fun start() {
        if (started) return
        started = true
        hint.setText(R.string.scan_hint)
        findViewById<View>(R.id.settings).visibility = View.GONE
        val pending = ProcessCameraProvider.getInstance(this)
        pending.addListener({
            try {
                val preview = Preview.Builder().build()
                preview.surfaceProvider = findViewById<PreviewView>(R.id.preview).surfaceProvider
                val analysis = ImageAnalysis.Builder().build()
                analysis.setAnalyzer(worker) { image -> image.use(::read) }
                pending.get().bindToLifecycle(this, CameraSelector.DEFAULT_BACK_CAMERA, preview, analysis)
            } catch (_: Exception) {
                // CameraX reports a missing, busy or disabled camera with several exception types.
                hint.setText(R.string.camera_failed)
            }
        }, ContextCompat.getMainExecutor(this))
    }

    private fun read(image: ImageProxy) {
        val plane = image.planes[0]
        val pixels = ByteArray(plane.buffer.remaining()).also(plane.buffer::get)
        val source = PlanarYUVLuminanceSource(
            pixels, plane.rowStride, pixels.size / plane.rowStride, 0, 0,
            image.width, minOf(image.height, pixels.size / plane.rowStride), false,
        )
        val text = try {
            reader.decode(BinaryBitmap(HybridBinarizer(source)), HINTS).text
        } catch (_: ReaderException) {
            return
        } finally {
            reader.reset()
        }
        runOnUiThread { found(text) }
    }

    private fun found(text: String) {
        when {
            isFinishing -> return
            readLink(text) != null -> {
                setResult(RESULT_OK, Intent().putExtra(TEXT, text))
                finish()
            }
            isWifiCode(text) -> hint.setText(R.string.scan_wifi)
            else -> hint.setText(R.string.scan_not_dive)
        }
    }

    companion object {
        const val TEXT = "text"
        private val HINTS = mapOf(
            DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE),
            DecodeHintType.TRY_HARDER to true,
        )
    }
}
