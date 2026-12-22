/*
 * Reference Kotlin integration spec for srceng-launcher_cn.
 *
 * This file lives under opengmod-android-ffi as a documented interface contract
 * and is NOT compiled into D:\dev\srceng-launcher_cn directly.
 *
 * Runtime alignment with srceng-launcher_cn:
 * - minSdk = 24, compileSdk = 35, ABIs = arm64-v8a / armeabi-v7a.
 * - Launcher/settings/update/theme code and ValveActivity2 stay Kotlin.
 * - Keep vendored src/org/libsdl/ in Java.
 * - Keep jniLibs.useLegacyPackaging = true and APP_LIB_PATH = applicationInfo.nativeLibraryDir.
 * - Non-secret preferences use the "mod" SharedPreferences file.
 * - Secrets (Steam refresh tokens) MUST go through Android Keystore-backed callbacks.
 * - GMA extraction keeps path-specific overwritePaths/skippedPaths via GmaArchive.extract.
 */
package me.nillerusr.opengmod

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedReader
import java.io.InputStreamReader
import java.net.HttpURLConnection
import java.net.InetAddress
import java.net.URL

/**
 * Host callbacks matching `ogm_platform_callbacks_t` in `include/opengmod_tools.h`.
 *
 * A small JNI shim in C links `libopengmod_android_ffi.so` to these methods when
 * loading natively via `System.loadLibrary("opengmod_android_ffi")`.
 */
interface OpenGModPlatformCallbacks {
    fun openBrowser(url: String): Boolean
    fun storeSecret(key: String, data: ByteArray): Boolean
    fun loadSecret(key: String): ByteArray?
    fun deleteSecret(key: String): Boolean
    fun moveToTrash(path: String): Boolean
    fun log(level: Int, tag: String, message: String)
}

/**
 * Default callback adapter for srceng-launcher_cn.
 *
 * Note: `storeSecret`/`loadSecret`/`deleteSecret` intentionally return failure/null
 * until wired to Android Keystore / EncryptedSharedPreferences so credentials are
 * never written in plaintext into `"mod"` SharedPreferences.
 */
class AndroidPlatformCallbacks(
    private val context: Context
) : OpenGModPlatformCallbacks {
    override fun openBrowser(url: String): Boolean {
        return try {
            val intent = Intent(Intent.ACTION_VIEW, Uri.parse(url)).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            context.startActivity(intent)
            true
        } catch (err: Throwable) {
            Log.w(TAG, "Failed to open browser: ${err.message}")
            false
        }
    }

    override fun storeSecret(key: String, data: ByteArray): Boolean {
        // TODO: Wire to Android Keystore (AES-GCM) before enabling token persistence.
        return false
    }

    override fun loadSecret(key: String): ByteArray? {
        return null
    }

    override fun deleteSecret(key: String): Boolean {
        return false
    }

    override fun moveToTrash(path: String): Boolean {
        // Android external storage has no universal desktop recycle bin; surface unsupported honestly.
        return false
    }

    override fun log(level: Int, tag: String, message: String) {
        when (level) {
            LOG_ERROR -> Log.e(tag, message)
            LOG_WARN -> Log.w(tag, message)
            LOG_INFO -> Log.i(tag, message)
            LOG_DEBUG -> Log.d(tag, message)
            else -> Log.v(tag, message)
        }
    }

    companion object {
        private const val TAG = "OpenGModFFI"
        const val LOG_TRACE = 0
        const val LOG_DEBUG = 1
        const val LOG_INFO = 2
        const val LOG_WARN = 3
        const val LOG_ERROR = 4
    }
}

/**
 * Structured error returned inside `{ "ok": false, "error": { "code", "message" } }`.
 */
class OpenGModRpcException(
    val code: String,
    override val message: String
) : RuntimeException("$code: $message")

/**
 * JNI wrapper over `libopengmod_android_ffi.so` (`include/opengmod_tools.h`).
 *
 * The native library must be packaged alongside `libSDL2.so`, `liblauncher.so`,
 * and `libfilesystem_stdio.so` in both `lib/arm64-v8a/` and `lib/armeabi-v7a/`
 * with `jniLibs.useLegacyPackaging = true`.
 */
class OpenGModToolsBridge private constructor(
    private var nativeHandle: Long
) : AutoCloseable {

    fun call(method: String, params: JSONObject = JSONObject()): Result<JSONObject> {
        val handle = nativeHandle
        if (handle == 0L) {
            return Result.failure(OpenGModRpcException("HANDLE_CLOSED", "Bridge has been closed"))
        }
        val raw = nativeCallJson(handle, method, params.toString())
            ?: return Result.failure(OpenGModRpcException("NULL_RESPONSE", "Native returned null"))
        return try {
            val envelope = JSONObject(raw)
            if (envelope.optBoolean("ok", false)) {
                Result.success(envelope.optJSONObject("data") ?: JSONObject())
            } else {
                val err = envelope.optJSONObject("error")
                val code = err?.optString("code", "UNKNOWN") ?: "UNKNOWN"
                val message = err?.optString("message", "Unknown FFI error") ?: "Unknown FFI error"
                Result.failure(OpenGModRpcException(code, message))
            }
        } catch (err: Throwable) {
            Result.failure(OpenGModRpcException("INVALID_ENVELOPE", err.message ?: "Bad JSON"))
        }
    }

    fun version(): Result<JSONObject> = call("version")

    fun ping(echo: String? = null): Result<JSONObject> {
        val params = JSONObject()
        if (echo != null) params.put("echo", echo)
        return call("ping", params)
    }

    fun capabilities(): Result<JSONObject> = call("capabilities.get")

    /**
     * Build launch arguments aligned with ValveActivity2 conventions.
     * Keep `APP_LIB_PATH` bound to `context.applicationInfo.nativeLibraryDir`.
     */
    fun buildLaunchArgs(
        gameDir: String = "garrysmod",
        branch: String? = "dev",
        width: Int? = null,
        height: Int? = null,
        skipIntro: Boolean = false,
        noBackgroundLevel: Boolean = true,
        language: String? = null,
        extraArgs: List<String> = emptyList()
    ): Result<JSONObject> {
        val params = JSONObject().apply {
            put("game_dir", gameDir)
            if (branch != null) put("branch", branch)
            if (width != null) put("width", width)
            if (height != null) put("height", height)
            put("novid", skipIntro)
            put("no_background_level", noBackgroundLevel)
            if (!language.isNullOrEmpty()) put("language", language)
            if (extraArgs.isNotEmpty()) put("extra_args", JSONArray(extraArgs))
        }
        return call("game.build_launch_args", params)
    }

    fun parseWorkshopInput(input: String): Result<JSONObject> {
        val params = JSONObject().put("input", input)
        return call("workshop.parse_input", params)
    }

    /**
     * Honest login-gated Steam status. Until authenticated, returns:
     * `logged_in = false`, `state = "login_required"`, `vac_supported = false`.
     */
    fun steamStatus(): Result<JSONObject> = call("steam.status")

    @Synchronized
    override fun close() {
        if (nativeHandle != 0L) {
            nativeFree(nativeHandle)
            nativeHandle = 0L
        }
    }

    companion object {
        private const val PREF_FILE = "mod"
        private const val PREF_KEY_GAME_PATH = "gamepath"
        private const val PREF_KEY_BRANCH = "ogm_branch"

        init {
            System.loadLibrary("opengmod_android_ffi")
        }

        /**
         * Create a bridge reading non-secret config defaults from `"mod"` SharedPreferences.
         */
        fun open(
            context: Context,
            callbacks: OpenGModPlatformCallbacks = AndroidPlatformCallbacks(context),
            ipcEndpoint: String? = null
        ): OpenGModToolsBridge {
            val prefs = context.getSharedPreferences(PREF_FILE, Context.MODE_PRIVATE)
            val config = JSONObject().apply {
                prefs.getString(PREF_KEY_GAME_PATH, null)?.let { put("game_root", it) }
                put("game_dir", "garrysmod")
                put("default_branch", prefs.getString(PREF_KEY_BRANCH, "dev") ?: "dev")
                if (!ipcEndpoint.isNullOrBlank()) put("ipc_endpoint", ipcEndpoint)
            }
            val handle = nativeInit(config.toString(), callbacks)
            check(handle != 0L) { "ogm_init failed for config=$config" }
            return OpenGModToolsBridge(handle)
        }

        @JvmStatic
        external fun nativeVersion(): String

        @JvmStatic
        private external fun nativeInit(
            configJson: String?,
            callbacks: OpenGModPlatformCallbacks?
        ): Long

        @JvmStatic
        private external fun nativeCallJson(
            handle: Long,
            method: String,
            paramsJson: String?
        ): String?

        @JvmStatic
        private external fun nativeFree(handle: Long)
    }
}

/**
 * Optional loopback-only HTTP/JSON client for talking to `opengmod-steam`'s
 * local IPC service (`127.0.0.1:<ephemeral_port>` + per-launch Bearer token).
 *
 * Uses only `java.net.HttpURLConnection` and `org.json` (zero extra dependencies,
 * Android minSdk 24 compatible). Never sends Bearer tokens to non-loopback hosts.
 */
class OpenGModIpcClient(
    private val host: String = "127.0.0.1",
    private val port: Int,
    private val bearerToken: String
) {
    init {
        val address = InetAddress.getByName(host)
        require(address.isLoopbackAddress) {
            "Refusing non-loopback IPC host: $host (must be 127.0.0.1 / ::1 / localhost)"
        }
        require(port in 1..65535) { "Invalid IPC port: $port" }
    }

    fun health(): Result<JSONObject> = request("GET", "/v1/health", authenticated = false)

    fun status(): Result<JSONObject> = request("GET", "/v1/status", authenticated = true)

    fun profile(): Result<JSONObject> = request("GET", "/v1/profile", authenticated = true)

    fun workshopInfo(workshopId: Long): Result<JSONObject> =
        request("GET", "/v1/workshop/info/$workshopId", authenticated = true)

    fun enqueueWorkshopDownload(
        workshopId: Long,
        outputDir: String,
        title: String? = null
    ): Result<JSONObject> {
        val body = JSONObject().apply {
            put("workshop_id", workshopId)
            put("output_dir", outputDir)
            if (!title.isNullOrBlank()) put("title", title)
        }.toString()
        return request("POST", "/v1/workshop/download", authenticated = true, jsonBody = body)
    }

    fun listWorkshopTasks(): Result<JSONObject> =
        request("GET", "/v1/workshop/tasks", authenticated = true)

    fun queryServers(): Result<JSONObject> =
        request("GET", "/v1/servers", authenticated = true)

    fun requestAuthTicket(appId: Int? = null): Result<JSONObject> {
        val body = JSONObject().apply {
            if (appId != null) put("app_id", appId)
        }.toString()
        return request("POST", "/v1/auth/ticket", authenticated = true, jsonBody = body)
    }

    private fun request(
        method: String,
        path: String,
        authenticated: Boolean,
        jsonBody: String? = null
    ): Result<JSONObject> {
        return try {
            val url = URL("http://$host:$port$path")
            val conn = (url.openConnection() as HttpURLConnection).apply {
                requestMethod = method
                connectTimeout = 3000
                readTimeout = 8000
                setRequestProperty("Accept", "application/json")
                if (authenticated) {
                    setRequestProperty("Authorization", "Bearer $bearerToken")
                }
                if (jsonBody != null) {
                    doOutput = true
                    setRequestProperty("Content-Type", "application/json; charset=utf-8")
                    outputStream.use { it.write(jsonBody.toByteArray(Charsets.UTF_8)) }
                }
            }

            val status = conn.responseCode
            val stream = if (status in 200..299) conn.inputStream else conn.errorStream
            val text = stream?.use { input ->
                BufferedReader(InputStreamReader(input, Charsets.UTF_8)).readText()
            }.orEmpty()
            conn.disconnect()

            if (status in 200..299) {
                Result.success(if (text.isNotBlank()) JSONObject(text) else JSONObject())
            } else {
                val errCode = when (status) {
                    401 -> "UNAUTHORIZED"
                    403 -> "LOGIN_REQUIRED"
                    else -> "HTTP_$status"
                }
                Result.failure(OpenGModRpcException(errCode, text.ifBlank { "HTTP $status" }))
            }
        } catch (err: Throwable) {
            Result.failure(OpenGModRpcException("IPC_ERROR", err.message ?: "Request failed"))
        }
    }
}
