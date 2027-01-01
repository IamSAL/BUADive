package com.buadive.phone

import android.Manifest
import android.annotation.SuppressLint
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.Typeface
import android.net.Uri
import android.net.http.SslError
import android.os.Build
import android.os.Bundle
import android.os.PowerManager
import android.os.SystemClock
import android.provider.Settings
import android.speech.tts.TextToSpeech
import android.speech.tts.UtteranceProgressListener
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.webkit.CookieManager
import android.webkit.PermissionRequest
import android.webkit.RenderProcessGoneDetail
import android.webkit.ServiceWorkerController
import android.webkit.SslErrorHandler
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebStorage
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts.RequestPermission
import androidx.activity.result.contract.ActivityResultContracts.StartActivityForResult
import androidx.core.net.toUri
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import org.json.JSONObject
import java.net.InetAddress
import java.net.UnknownHostException
import java.util.Locale

// A sleeping Mac never answers, and the WebView itself would wait for minutes.
private const val PATIENCE = 15_000L
private const val CRASH_LOOP = 30_000L
private val OUTSIDE = setOf("https", "http", "mailto")

fun appSettings(context: Context) =
    Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, "package:${context.packageName}".toUri())

/** Shows the Mac's page full screen, and a screen of its own when there is no page to show. */
class MainActivity : ComponentActivity() {
    private lateinit var store: Store
    private lateinit var holder: ViewGroup
    private lateinit var message: View
    private var web: WebView? = null
    private var address: String? = null
    private var failed = false
    private var loaded = false

    /** A link for the page, which can take it only once it runs. */
    private var handing: Link? = null
    private var crashedAt = 0L
    private var voice: TextToSpeech? = null
    private var microphone: PermissionRequest? = null
    private var explained = false

    /** Read by the bridge on the WebView's own thread. */
    @Volatile
    var showsPairedMac = false
        private set

    @Volatile
    private var origin: String? = null

    @Volatile
    private var savedCookies = emptyList<String?>()

    private val askMicrophone = registerForActivityResult(RequestPermission()) { granted ->
        microphone?.let { if (granted) it.grant(arrayOf(PermissionRequest.RESOURCE_AUDIO_CAPTURE)) else it.deny() }
        microphone = null
        changed()
    }
    private val askPost = registerForActivityResult(RequestPermission()) { granted ->
        // Android stops asking after a second refusal, but a dismissed question looks almost the same.
        val canAsk = shouldShowRequestPermissionRationale(Manifest.permission.POST_NOTIFICATIONS)
        store.notificationsBlocked = !granted && !canAsk && (explained || store.askedNotifications)
        store.askedNotifications = true
        ConnectionService.sync(this)
        changed()
    }
    private val settings = registerForActivityResult(StartActivityForResult()) {
        if (store.notificationsOn()) store.notificationsBlocked = false
        ConnectionService.sync(this)
        changed()
    }
    private val scanner = registerForActivityResult(StartActivityForResult()) { result ->
        result.data?.getStringExtra(ScanActivity.TEXT)?.let(::open)
    }

    private val back = object : OnBackPressedCallback(false) {
        override fun handleOnBackPressed() {
            web?.goBack()
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge(SystemBarStyle.dark(Color.TRANSPARENT), SystemBarStyle.dark(Color.TRANSPARENT))
        store = Store(this)
        setContentView(R.layout.main)
        holder = findViewById(R.id.page)
        message = findViewById(R.id.message)
        val regular = Typeface.createFromAsset(assets, "Inter-Regular.ttf")
        val bold = Typeface.createFromAsset(assets, "Inter-SemiBold.ttf")
        for (id in listOf(R.id.text, R.id.quiet)) findViewById<TextView>(id).typeface = regular
        for (id in listOf(R.id.title, R.id.button)) findViewById<TextView>(id).typeface = bold
        ViewCompat.setOnApplyWindowInsetsListener(findViewById(R.id.root)) { view, insets ->
            val edges = insets.getInsets(
                WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout() or WindowInsetsCompat.Type.ime(),
            )
            view.setPadding(edges.left, edges.top, edges.right, edges.bottom)
            WindowInsetsCompat.CONSUMED
        }
        onBackPressedDispatcher.addCallback(this, back)
        ServiceWorkerController.getInstance().serviceWorkerWebSettings.apply {
            allowFileAccess = false
            allowContentAccess = false
        }
        // A link counts once. After that Android hands it back with every restored activity.
        val fresh = savedInstanceState == null && intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY == 0
        val link = intent.data?.takeIf { fresh }
        if (link != null) open(link.toString()) else start(if (fresh) computerIn(intent) else null)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        intent.data?.let { return open(it.toString()) }
        computerIn(intent)?.let(::showComputer)
    }

    /** Any app can send an intent, so only a computer of the list counts. */
    private fun computerIn(intent: Intent) =
        intent.getStringExtra(AT)?.takeIf { base -> store.computers.any { it.mac.base == base } }

    override fun onStart() {
        super.onStart()
        ConnectionService.onScreen = true
        ConnectionService.sync(this)
        if (failed) load()
    }

    override fun onStop() {
        super.onStop()
        CookieManager.getInstance().flush()
        ConnectionService.onScreen = false
    }

    override fun onDestroy() {
        super.onDestroy()
        stopSpeaking()
        dropPage()
    }

    // Connecting

    private fun start(computer: String? = null) {
        val mac = store.mac
        if (mac == null) showWelcome() else connect(mac, mac.base + "/" + computer?.let(::at).orEmpty())
    }

    private fun showComputer(base: String) {
        if (!loaded) return start(base)
        showPage()
        // Loading the page again would end a recording.
        web?.evaluateJavascript("location.replace(${JSONObject.quote("/" + at(base))})", null)
    }

    private fun open(text: String) {
        val link = readLink(text)
        val current = store.mac
        // A page still loading behind the question would cover it.
        if (message.visibility == View.VISIBLE) dropPage()
        failed = false
        handing = null
        if (link == null) return show(
            R.string.bad_link_title, getString(R.string.bad_link_text), R.string.scan_code, ::scan,
            if (current == null) null else R.string.go_back, ::returnToPage,
        )
        when (route(link, current, store.computers.any { store.cookie(it.mac) != null })) {
            Route.PAIR -> pair(link)
            Route.REPLACE -> replace(link)
            Route.ASK -> askReplace(link)
            Route.PAGE -> {
                handing = link
                if (web == null) start() else handOver()
            }
        }
    }

    private fun askReplace(link: Link) {
        val current = store.mac ?: return replace(link)
        show(
            R.string.replace_title,
            if (current.host == link.mac.host) getString(R.string.replace_same_text)
            else getString(R.string.replace_text, current.host, link.mac.host),
            R.string.replace, { replace(link) },
            R.string.keep, ::returnToPage,
        )
    }

    /** Lets the page add the computer of a link to its list. A page from before there were lists can't. */
    private fun handOver() {
        // The page comes to the front once it is there, and would cover the question.
        if (!loaded || message.visibility == View.VISIBLE) return
        val link = handing ?: return
        handing = null
        val value = JSONObject().put("base", link.mac.base).put("code", link.code)
        web?.evaluateJavascript("typeof diveAppLink === 'function' && (diveAppLink($value), true)") {
            if (it != "true") askReplace(link)
        }
    }

    fun keepComputers(list: String) {
        val home = store.mac ?: return
        store.computers = readComputers(list, home) ?: return
        CookieManager.getInstance().flush()
        ConnectionService.sync(this)
    }

    private fun replace(link: Link) {
        disconnect()
        pair(link)
    }

    /** The page reads the code from the address and pairs itself, so the cookie lands in the WebView. */
    private fun pair(link: Link) {
        store.mac = link.mac
        connect(link.mac, "${link.mac.base}/#pair=${link.code}")
    }

    private fun returnToPage() {
        if (web == null || !showsPairedMac) return start()
        showPage()
    }

    private fun showPage() {
        message.visibility = View.GONE
        holder.importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_AUTO
        // Without focus the page may not use the clipboard.
        web?.requestFocus()
        back.isEnabled = web?.canGoBack() == true
    }

    private fun connect(mac: Mac, to: String) {
        origin = mac.base
        address = to
        load()
    }

    private fun load() {
        val address = address ?: return
        failed = false
        show(R.string.connecting)
        // Loading the same address again, code included, would only jump to that code within the failed page.
        dropPage()
        holder.postDelayed(giveUp, PATIENCE)
        newPage().loadUrl(address)
    }

    private val giveUp = Runnable {
        web?.stopLoading()
        showUnreachable()
    }

    private fun disconnect() {
        store.mac = null
        origin = null
        address = null
        failed = false
        dropPage()
        CookieManager.getInstance().removeAllCookies(null)
        CookieManager.getInstance().flush()
        WebStorage.getInstance().deleteAllData()
        keepAwake(false)
        stopSpeaking()
        ConnectionService.sync(this)
    }

    private fun dropPage() {
        holder.removeCallbacks(giveUp)
        showsPairedMac = false
        loaded = false
        back.isEnabled = false
        microphone = null
        holder.removeAllViews()
        web?.destroy()
        web = null
    }

    @SuppressLint("SetJavaScriptEnabled")
    private fun newPage() = WebView(this).also { view ->
        view.setBackgroundColor(Color.BLACK)
        view.settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            allowFileAccess = false
            allowContentAccess = false
            mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
            setGeolocationEnabled(false)
            setNeedInitialFocus(false)
        }
        view.addJavascriptInterface(Bridge(this, store), "DiveApp")
        view.webViewClient = Client()
        view.webChromeClient = Chrome()
        view.setDownloadListener { url, _, _, _, _ -> openOutside(url.toUri()) }
        // Certificate exceptions belong to the Mac they were made for.
        view.clearSslPreferences()
        holder.addView(view)
        web = view
    }

    private fun openOutside(uri: Uri) {
        if (uri.scheme?.lowercase() !in OUTSIDE) return
        try {
            startActivity(Intent(Intent.ACTION_VIEW, uri).addCategory(Intent.CATEGORY_BROWSABLE))
        } catch (_: ActivityNotFoundException) {
            // Nothing on this phone opens it.
        }
    }

    // Screens of the app itself

    private fun show(
        title: Int, text: String? = null, button: Int? = null, onButton: () -> Unit = {},
        quiet: Int? = null, onQuiet: () -> Unit = {},
    ) {
        findViewById<TextView>(R.id.title).setText(title)
        fill(R.id.text, text) {}
        fill(R.id.button, button?.let(::getString), onButton)
        fill(R.id.quiet, quiet?.let(::getString), onQuiet)
        message.visibility = View.VISIBLE
        holder.importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
        back.isEnabled = false
    }

    private fun fill(id: Int, text: String?, action: () -> Unit) {
        val view = findViewById<TextView>(id)
        view.text = text
        view.visibility = if (text == null) View.GONE else View.VISIBLE
        if (view.isClickable) view.setOnClickListener { action() }
    }

    private fun showWelcome() =
        show(R.string.welcome_title, getString(R.string.welcome_text), R.string.scan_code, ::scan)

    private fun showUnreachable() = showFailure(
        R.string.unreachable_title,
        if (store.mac?.pin == null) R.string.unreachable_tailscale else R.string.unreachable_wifi,
    )

    private fun showFailure(title: Int, text: Int) {
        failed = true
        holder.removeCallbacks(giveUp)
        loaded = false
        handing?.let { link ->
            handing = null
            // The WebView is still in the middle of reporting the failure.
            holder.post {
                failed = false
                dropPage()
                askReplace(link)
            }
            return
        }
        show(title, getString(text), R.string.try_again, ::load, R.string.scan_new_code, ::scan)
    }

    // What the bridge asks for

    private fun changed() {
        if (showsPairedMac) web?.evaluateJavascript("window.diveAppChanged?.()", null)
    }

    fun askNotifications() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU || store.notificationsBlocked || hasPostPermission()) {
            settings.launch(
                Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_APP_PACKAGE, packageName),
            )
            return
        }
        explained = shouldShowRequestPermissionRationale(Manifest.permission.POST_NOTIFICATIONS)
        askPost.launch(Manifest.permission.POST_NOTIFICATIONS)
    }

    private fun hasPostPermission() = Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
        checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED

    fun runsInBackground() = getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(packageName)

    // Play allows this for few apps. Dive isn't on Play, and Doze would delay every approval without it.
    @SuppressLint("BatteryLife")
    fun askBackground() = settings.launch(
        Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, "package:$packageName".toUri()),
    )

    fun openAppSettings() = settings.launch(appSettings(this))

    fun keepAwake(on: Boolean) {
        val flag = WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON
        if (on) window.addFlags(flag) else window.clearFlags(flag)
    }

    fun speak(text: String, language: String) {
        stopSpeaking()
        lateinit var mine: TextToSpeech
        fun ended(ok: Boolean) = runOnUiThread { if (voice === mine) spoke(ok) }
        mine = TextToSpeech(this) { status ->
            // Without any speech engine this runs before the constructor returns.
            holder.post {
                if (voice !== mine) return@post
                mine.setOnUtteranceProgressListener(object : UtteranceProgressListener() {
                    override fun onStart(id: String) = Unit
                    override fun onDone(id: String) = ended(true)

                    @Deprecated("Deprecated in Java")
                    override fun onError(id: String) = ended(false)
                })
                val words = text.take(TextToSpeech.getMaxSpeechInputLength())
                // A voice that needs the network would send Dive's answers to its maker.
                val voices = if (status == TextToSpeech.SUCCESS) mine.voices.orEmpty() else emptySet()
                val fits = voices.filter {
                    !it.isNetworkConnectionRequired && TextToSpeech.Engine.KEY_FEATURE_NOT_INSTALLED !in it.features &&
                        Locale.forLanguageTag(it.locale.toLanguageTag()).language == language
                }
                val best = fits.find { it.locale == Locale.getDefault() } ?: fits.maxByOrNull { it.quality }
                val started = best != null && mine.setVoice(best) == TextToSpeech.SUCCESS &&
                    mine.speak(words, TextToSpeech.QUEUE_FLUSH, null, "answer") == TextToSpeech.SUCCESS
                if (!started) spoke(false)
            }
        }
        voice = mine
    }

    /** The page shows Stop reading until it hears this. */
    private fun spoke(ok: Boolean) {
        stopSpeaking()
        if (showsPairedMac) web?.evaluateJavascript("window.diveAppSpoke?.($ok)", null)
    }

    fun stopSpeaking() {
        voice?.shutdown()
        voice = null
    }

    fun scan() = scanner.launch(Intent(this, ScanActivity::class.java))

    fun forget() {
        disconnect()
        showWelcome()
    }

    private inner class Chrome : WebChromeClient() {
        override fun onPermissionRequest(request: PermissionRequest) {
            val wanted = PermissionRequest.RESOURCE_AUDIO_CAPTURE
            if (originOf(request.origin.toString()) != origin || wanted !in request.resources) return request.deny()
            if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
                return request.grant(arrayOf(wanted))
            }
            microphone?.deny()
            microphone = request
            askMicrophone.launch(Manifest.permission.RECORD_AUDIO)
        }

        override fun onPermissionRequestCanceled(request: PermissionRequest) {
            if (microphone === request) microphone = null
        }
    }

    private inner class Client : WebViewClient() {
        override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
            if (originOf(request.url.toString()) == origin) return false
            if (request.isForMainFrame && request.hasGesture()) openOutside(request.url)
            return true
        }

        override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse? {
            val from = originOf(request.url.toString())
            val mac = store.mac
            val other = !request.isForMainFrame && mac?.base == origin && mac?.mayReach(request.url.toString()) == true
            if (from != origin && !other && request.url.scheme in setOf("http", "https", "file", "content")) {
                return blocked()
            }
            if ((request.isForMainFrame || other) && mac?.pin == null && isPublic(request.url.host.orEmpty())) {
                if (!other) view.post { if (view === web) showUnreachable() }
                return blocked()
            }
            // The page pairs without telling the app. Its next request carries the new cookie.
            val cookies = store.computers.map { store.cookie(it.mac) }
            if (cookies != savedCookies) view.post {
                savedCookies = cookies
                // The WebView itself writes cookies half a minute later, too late if Android ends the app.
                CookieManager.getInstance().flush()
                if (ConnectionService.onScreen) ConnectionService.sync(this@MainActivity)
            }
            return null
        }

        private fun blocked() = WebResourceResponse("text/plain", "utf-8", 403, "Blocked", emptyMap(), "".byteInputStream())

        /** Anyone can publish a ts.net name on the internet. Only the user's own network gives it a Tailscale address. */
        private fun isPublic(host: String) = try {
            !InetAddress.getAllByName(host).all { isTailscale(it.address) }
        } catch (_: UnknownHostException) {
            false
        }

        override fun onPageStarted(view: WebView, url: String, favicon: Bitmap?) {
            showsPairedMac = originOf(url) == origin
            loaded = false
            keepAwake(false)
        }

        override fun onPageFinished(view: WebView, url: String) {
            if (view !== web || failed || !showsPairedMac) return
            loaded = true
            handOver()
        }

        override fun onPageCommitVisible(view: WebView, url: String) {
            if (failed || !showsPairedMac) return
            holder.removeCallbacks(giveUp)
            address = store.mac?.base + "/"
            showPage()
            handOver()
        }

        override fun doUpdateVisitedHistory(view: WebView, url: String, isReload: Boolean) {
            back.isEnabled = view.canGoBack() && message.visibility == View.GONE
        }

        override fun onReceivedError(view: WebView, request: WebResourceRequest, error: WebResourceError) {
            if (request.isForMainFrame && !failed) showUnreachable()
        }

        override fun onReceivedHttpError(view: WebView, request: WebResourceRequest, response: WebResourceResponse) {
            if (request.isForMainFrame && response.statusCode >= 500) showFailure(R.string.closed_title, R.string.closed_text)
        }

        // Only the exact certificate the user's Mac showed when it was paired is accepted.
        @SuppressLint("WebViewClientOnReceivedSslError")
        override fun onReceivedSslError(view: WebView, handler: SslErrorHandler, error: SslError) {
            val pin = store.mac?.pin
            if (pin != null && originOf(error.url) == origin && error.certificate.x509Certificate?.matches(pin) == true) {
                handler.proceed()
                return
            }
            handler.cancel()
            // Another computer's certificate says nothing about the one this page is from.
            if (originOf(error.url) != origin) return
            showFailure(R.string.untrusted_title, R.string.untrusted_text)
        }

        override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
            if (view !== web) return true
            val now = SystemClock.elapsedRealtime()
            val again = crashedAt != 0L && now - crashedAt < CRASH_LOOP
            crashedAt = now
            dropPage()
            if (again) showFailure(R.string.crashed_title, R.string.crashed_text) else load()
            return true
        }
    }

    companion object {
        const val AT = "at"
    }
}
