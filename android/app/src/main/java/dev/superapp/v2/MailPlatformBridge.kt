/**
 * Android OS platform bridge for the shared Rust `superapp-mail` engine:
 * - `AndroidCredentialBridge`: hardware-backed AndroidKeyStore AES-256-GCM encryption
 *   over private SharedPreferences (invoked directly from Rust via JNI).
 * - External URL opener (`https://` / `http://`), `FileProvider` attachment & sanitized
 *   browser HTML opener, and Storage Access Framework (SAF) attachment caching.
 */
package dev.superapp.v2

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.OpenableColumns
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import android.util.Log
import androidx.core.content.FileProvider
import java.io.File
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

class AndroidCredentialBridge(context: Context) {
    private val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    @Suppress("unused") // Called from Rust JNI (`crates/android-jni/src/lib.rs`)
    fun getSecret(key: String): String? {
        val raw = prefs.getString(key, null) ?: return null
        val parts = raw.split(":", limit = 2)
        if (parts.size != 2) return null
        val iv = Base64.decode(parts[0], Base64.NO_WRAP)
        val ciphertext = Base64.decode(parts[1], Base64.NO_WRAP)
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.DECRYPT_MODE, getOrCreateSecretKey(), GCMParameterSpec(128, iv))
        return String(cipher.doFinal(ciphertext), Charsets.UTF_8)
    }

    @Suppress("unused") // Called from Rust JNI (`crates/android-jni/src/lib.rs`)
    fun setSecret(key: String, value: String) {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, getOrCreateSecretKey())
        val iv = Base64.encodeToString(cipher.iv, Base64.NO_WRAP)
        val enc = Base64.encodeToString(
            cipher.doFinal(value.toByteArray(Charsets.UTF_8)),
            Base64.NO_WRAP,
        )
        prefs.edit().putString(key, "$iv:$enc").commit()
    }

    @Suppress("unused") // Called from Rust JNI (`crates/android-jni/src/lib.rs`)
    fun deleteSecret(key: String) {
        prefs.edit().remove(key).commit()
    }

    private fun getOrCreateSecretKey(): SecretKey {
        val ks = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        val existing = ks.getKey(KEY_ALIAS, null) as? SecretKey
        if (existing != null) return existing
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
    }
}

data class PickedAttachmentFile(
    val filename: String,
    val mimeType: String,
    val sizeBytes: Long,
    val localPath: String,
)

object MailPlatformBridge {
    private const val TAG = "MailPlatformBridge"
    private const val FILE_PROVIDER_AUTH = "dev.superapp.v2.fileprovider"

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
