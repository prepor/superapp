/**
 * Android OS platform bridge for the shared Rust `superapp-mail`, `superapp-agents`,
 * and `superapp-sync` engines:
 * - `AndroidCredentialBridge`: hardware-backed AndroidKeyStore AES-256-GCM encryption
 *   over private SharedPreferences with durable synchronous `commit()` status checks,
 *   explicit `KEY_INVALIDATED` vs `NOT_FOUND` classification, `EXTRA_IS_SENSITIVE`
 *   60-second conditional-SHA-256 clipboard copy, and `ANDROID_ID` install fingerprint.
 * - External URL opener (`https://` / `http://`), `FileProvider` attachment & sanitized
 *   browser HTML opener, and Storage Access Framework (SAF) attachment caching.
 */
package dev.superapp.v2

import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.PersistableBundle
import android.provider.OpenableColumns
import android.provider.Settings
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.util.Base64
import android.util.Log
import androidx.core.content.FileProvider
import java.io.File
import java.security.KeyStore
import java.security.MessageDigest
import java.security.UnrecoverableKeyException
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Pure testable classifier mapping Keystore/GCM decryption exceptions to the exact JNI status
 * protocol (`FOUND:`, `NOT_FOUND`, `KEY_INVALIDATED:`, `ERROR:`).
 */
internal fun isKeystoreInvalidationException(err: Throwable): Boolean =
    err is KeyPermanentlyInvalidatedException ||
        err is AEADBadTagException ||
        err is UnrecoverableKeyException

internal fun classifyKeystoreReadException(err: Throwable): String {
    val msg = err.message ?: err::class.java.simpleName
    return if (isKeystoreInvalidationException(err)) {
        "KEY_INVALIDATED:$msg"
    } else {
        "ERROR:$msg"
    }
}

/** Pure SHA-256 hex digest helper for conditional sensitive clipboard auto-clearing. */
internal fun sha256HexUtf8(text: String): String {
    val digest = MessageDigest.getInstance("SHA-256").digest(text.toByteArray(Charsets.UTF_8))
    return digest.joinToString("") { "%02x".format(it) }
}

/** Pure predicate checking whether the current clipboard contents still match the copied secret. */
internal fun shouldClearSensitiveClipboard(currentClipboardText: String?, expectedSha256Hex: String): Boolean {
    if (currentClipboardText.isNullOrEmpty()) return false
    return sha256HexUtf8(currentClipboardText) == expectedSha256Hex
}

class AndroidCredentialBridge(context: Context) {
    private val appContext = context.applicationContext
    private val prefs = appContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
    private val mainHandler = Handler(Looper.getMainLooper())

    @Suppress("unused") // Called from Rust JNI (`crates/android-jni/src/lib.rs`)
    fun getSecret(key: String): String? {
        val status = getSecretWithStatus(key)
        return if (status.startsWith("FOUND:")) {
            status.removePrefix("FOUND:")
        } else {
            null
        }
    }

    @Suppress("unused") // Called from Rust JNI (`crates/android-jni/src/lib.rs`)
    fun getSecretWithStatus(key: String): String {
        val raw = prefs.getString(key, null) ?: return "NOT_FOUND"
        val parts = raw.split(":", limit = 2)
        if (parts.size != 2) return "KEY_INVALIDATED:corrupt_ciphertext_envelope"
        return try {
            val iv = Base64.decode(parts[0], Base64.NO_WRAP)
            val ciphertext = Base64.decode(parts[1], Base64.NO_WRAP)
            val cipher = Cipher.getInstance(TRANSFORMATION)
            cipher.init(Cipher.DECRYPT_MODE, getOrCreateSecretKey(), GCMParameterSpec(128, iv))
            val plaintext = String(cipher.doFinal(ciphertext), Charsets.UTF_8)
            "FOUND:$plaintext"
        } catch (err: Throwable) {
            classifyKeystoreReadException(err)
        }
    }

    @Suppress("unused") // Called from Rust JNI (`crates/android-jni/src/lib.rs`)
    fun setSecret(key: String, value: String): Boolean {
        return try {
            encryptAndCommitSecret(key, value, regenerateKey = false)
        } catch (err: Throwable) {
            if (isKeystoreInvalidationException(err)) {
                // Recover cleanly from a permanently invalidated AndroidKeyStore alias (e.g.
                // after D2D backup restore or lock-screen reset) by deleting the dead alias and
                // generating a fresh AES-256-GCM key before encrypting!
                runCatching { encryptAndCommitSecret(key, value, regenerateKey = true) }
                    .getOrDefault(false)
            } else {
                false
            }
        }
    }

    private fun encryptAndCommitSecret(key: String, value: String, regenerateKey: Boolean): Boolean {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, getOrCreateSecretKey(regenerate = regenerateKey))
        val iv = Base64.encodeToString(cipher.iv, Base64.NO_WRAP)
        val enc = Base64.encodeToString(
            cipher.doFinal(value.toByteArray(Charsets.UTF_8)),
            Base64.NO_WRAP,
        )
        // Synchronous durable commit() — returns false on I/O failure so Rust fails closed!
        return prefs.edit().putString(key, "$iv:$enc").commit()
    }

    @Suppress("unused") // Called from Rust JNI (`crates/android-jni/src/lib.rs`)
    fun deleteSecret(key: String): Boolean {
        return prefs.edit().remove(key).commit()
    }

    @Suppress("unused") // Called from Rust JNI (`crates/android-jni/src/lib.rs`)
    fun getInstallFingerprint(): String {
        return runCatching {
            Settings.Secure.getString(appContext.contentResolver, Settings.Secure.ANDROID_ID)
                .orEmpty()
        }.getOrDefault("")
    }

    @Suppress("unused") // Called from Rust JNI (`crates/android-jni/src/lib.rs`)
    fun getDeviceDisplayName(): String {
        val model = Build.MODEL?.trim().orEmpty()
        return if (model.isNotEmpty()) model else "Android"
    }

    @Suppress("unused") // Called from Rust JNI (`crates/android-jni/src/lib.rs`)
    fun copySensitiveText(text: String, clearAfterMs: Long): Boolean {
        val cm = appContext.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
            ?: return false
        val expectedSha = sha256HexUtf8(text)
        val clip = ClipData.newPlainText("Superapp Pairing Token", text).apply {
            val extras = PersistableBundle().apply {
                putBoolean(EXTRA_IS_SENSITIVE, true)
            }
            description.extras = extras
        }
        return runCatching {
            cm.setPrimaryClip(clip)
            if (clearAfterMs > 0L) {
                mainHandler.postDelayed(
                    {
                        runCatching {
                            val cur = cm.primaryClip
                                ?.takeIf { it.itemCount > 0 }
                                ?.getItemAt(0)
                                ?.coerceToText(appContext)
                                ?.toString()
                            if (shouldClearSensitiveClipboard(cur, expectedSha)) {
                                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                                    cm.clearPrimaryClip()
                                } else {
                                    cm.setPrimaryClip(ClipData.newPlainText("", ""))
                                }
                            }
                        }
                    },
                    clearAfterMs,
                )
            }
            true
        }.getOrDefault(false)
    }

    private fun getOrCreateSecretKey(regenerate: Boolean = false): SecretKey {
        val ks = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        if (regenerate) {
            runCatching {
                if (ks.containsAlias(KEY_ALIAS)) {
                    ks.deleteEntry(KEY_ALIAS)
                }
            }
        } else {
            val existing = ks.getKey(KEY_ALIAS, null) as? SecretKey
            if (existing != null) return existing
        }
        val keyGen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE)
        val spec = KeyGenParameterSpec.Builder(
            KEY_ALIAS,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
        )
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .build()
        keyGen.init(spec)
        return keyGen.generateKey()
    }

    private companion object {
        const val ANDROID_KEYSTORE = "AndroidKeyStore"
        const val KEY_ALIAS = "superapp_mail_master_key_v1"
        const val PREFS_NAME = "superapp_mail_keystore_v1"
        const val TRANSFORMATION = "AES/GCM/NoPadding"
        // Standard API 33+ constant (`ClipDescription.EXTRA_IS_SENSITIVE`), also honored by
        // Gboard / Samsung Keyboard clipboard history managers on older API levels.
        const val EXTRA_IS_SENSITIVE = "android.content.extra.IS_SENSITIVE"
    }
}

data class PickedAttachmentFile(
    val filename: String,
    val mimeType: String,
    val sizeBytes: Long,
    val localPath: String,
)

internal fun isGmailOAuthLaunchEffect(kind: String, label: String): Boolean =
    kind == "openUrl" && label == "Gmail OAuth"

object MailPlatformBridge {
    private const val TAG = "MailPlatformBridge"
    private const val FILE_PROVIDER_AUTH = "dev.superapp.v2.fileprovider"
    private const val EXTRA_CUSTOM_TABS_SESSION = "android.support.customtabs.extra.SESSION"
    private const val EXTRA_CUSTOM_TABS_TITLE_VISIBILITY =
        "android.support.customtabs.extra.TITLE_VISIBILITY"
    private const val CUSTOM_TABS_SHOW_PAGE_TITLE = 1

    fun openExternalUrl(context: Context, url: String) {
        if (!url.startsWith("https://", ignoreCase = true) &&
            !url.startsWith("http://", ignoreCase = true)
        ) {
            return
        }
        runCatching {
            val intent = Intent(Intent.ACTION_VIEW, Uri.parse(url)).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            context.startActivity(intent)
        }.onFailure { err ->
            Log.e(TAG, "Failed to open URL: $url", err)
        }
    }

    /**
     * Launches browser OAuth inside a Chrome Custom Tab attached to `MainActivity`'s task
     * (when `context` is an `Activity`) and starts [OAuthKeepAliveService] first so Android's
     * Cached App Freezer / Samsung Freecess cannot freeze our `127.0.0.1` loopback listener
     * while the user completes Google's consent flow.
     */
    fun openOAuthUrl(context: Context, url: String) {
        if (!url.startsWith("https://", ignoreCase = true) &&
            !url.startsWith("http://", ignoreCase = true)
        ) {
            return
        }
        OAuthKeepAliveService.start(context.applicationContext)
        val launched = runCatching {
            val customTabExtras = Bundle().apply {
                putBinder(EXTRA_CUSTOM_TABS_SESSION, null)
            }
            val intent = Intent(Intent.ACTION_VIEW, Uri.parse(url)).apply {
                putExtras(customTabExtras)
                putExtra(EXTRA_CUSTOM_TABS_TITLE_VISIBILITY, CUSTOM_TABS_SHOW_PAGE_TITLE)
                if (context !is Activity) {
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }
            }
            context.startActivity(intent)
            true
        }.onFailure { err ->
            Log.w(TAG, "Custom Tab OAuth launch failed, falling back to external browser", err)
        }.getOrDefault(false)
        if (!launched) {
            openExternalUrl(context, url)
        }
    }

    fun openLocalFile(context: Context, path: String, mimeType: String) {
        val file = File(path)
        if (!file.exists()) return
        runCatching {
            val uri = FileProvider.getUriForFile(context, FILE_PROVIDER_AUTH, file)
            val resolvedMime = when {
                mimeType.isNotBlank() && mimeType != "*/*" -> mimeType
                file.name.endsWith(".html", ignoreCase = true) -> "text/html"
                file.name.endsWith(".pdf", ignoreCase = true) -> "application/pdf"
                file.name.endsWith(".png", ignoreCase = true) -> "image/png"
                file.name.endsWith(".jpg", ignoreCase = true) ||
                    file.name.endsWith(".jpeg", ignoreCase = true) -> "image/jpeg"
                else -> "*/*"
            }
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, resolvedMime)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            context.startActivity(intent)
        }.onFailure { err ->
            Log.e(TAG, "Failed to open local file: $path", err)
        }
    }

    fun copyUriToAttachmentCache(context: Context, uri: Uri): PickedAttachmentFile? {
        return runCatching {
            val resolver = context.contentResolver
            var name = "attachment"
            resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                if (c.moveToFirst()) {
                    val idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (idx >= 0) {
                        c.getString(idx)?.takeIf { it.isNotBlank() }?.let { name = it }
                    }
                }
            }
            val safeName = name.replace(Regex("[^A-Za-z0-9._-]"), "_")
            val mime = resolver.getType(uri) ?: "application/octet-stream"
            val dir = File(context.filesDir, "mail_attachments").apply { mkdirs() }
            val dest = File(dir, "${System.currentTimeMillis()}-$safeName")
            resolver.openInputStream(uri)?.use { input ->
                dest.outputStream().use { output -> input.copyTo(output) }
            } ?: return null
            PickedAttachmentFile(
                filename = name,
                mimeType = mime,
                sizeBytes = dest.length(),
                localPath = dest.absolutePath,
            )
        }.onFailure { err ->
            Log.e(TAG, "Failed to copy SAF attachment", err)
        }.getOrNull()
    }
}
