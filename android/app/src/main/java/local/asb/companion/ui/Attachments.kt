package local.asb.companion.ui

import android.content.Context
import android.net.Uri
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import java.io.ByteArrayOutputStream
import java.io.InputStream
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/** Contract F attachment limits and retention window on the phone. */
const val MAX_ATTACHMENT_COUNT = 4
const val MAX_ATTACHMENT_BYTES = 10L * 1024L * 1024L
const val ATTACHMENT_TTL_MS = 10 * 60_000L

const val ATTACH_LIMIT_LINE = "You can attach up to 4 files."
const val ATTACH_TOO_LARGE_LINE = "Files must be 10 MiB or smaller."
const val ATTACH_EMPTY_LINE = "Empty files cannot be attached."
const val ATTACH_UPLOAD_FAILED = "Could not upload the file. Try again."
const val ATTACH_MISSING_ERROR = "A file is missing. Attach it again."

enum class AttachmentKind { Photo, File }

/**
 * One file chosen by the user for the current draft. It uploads at the pick. The bytes are read on demand from the picker URI during
 * upload and never saved in app storage. [uploadedId] is kept for [ATTACHMENT_TTL_MS] (10 minutes), after which Send uploads again.
 * Only [uploadedEngine] ("" is the paired PC) knows this ID, so Send to another engine uploads again too.
 */
data class PickedAttachment(
    val key: String,
    val name: String,
    val size: Long,
    val readBytes: suspend () -> ByteArray?,
    val uploadedId: String? = null,
    val uploadedAtMs: Long = 0L,
    val uploadedEngine: String = "",
    val progress: Float? = null,
) {
    fun hasFreshUpload(nowMs: Long, engine: String = ""): Boolean =
        uploadedId != null && uploadedEngine == engine && nowMs >= uploadedAtMs && nowMs - uploadedAtMs < ATTACHMENT_TTL_MS
}

/** Reads up to [maxBytes] from [input]; returns null when empty or when the stream exceeds [maxBytes]. */
internal fun readLimitedBytes(input: InputStream, maxBytes: Long = MAX_ATTACHMENT_BYTES): ByteArray? {
    val buffer = ByteArray(16 * 1024)
    val out = ByteArrayOutputStream()
    var total = 0L
    while (true) {
        val read = input.read(buffer)
        if (read < 0) break
        total += read
        if (total > maxBytes) return null
        out.write(buffer, 0, read)
    }
    return if (total == 0L) null else out.toByteArray()
}

private val attachmentSeq = AtomicLong(0L)

/** [resolvePickedUri] of each of [uris], off the main thread: a provider of cloud files can block on its calls. */
internal suspend fun resolvePickedUris(context: Context, uris: List<Uri>): List<PickedAttachment> =
    withContext(Dispatchers.IO) { uris.map { resolvePickedUri(context, it) } }

/** Resolves display name and size of one system picker [uri] without copying any file into app storage. */
internal fun resolvePickedUri(context: Context, uri: Uri): PickedAttachment {
    val resolver = context.contentResolver
    var displayName = ""
    var size = -1L
    try {
        resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { cursor ->
            if (cursor.moveToFirst()) {
                val nameIndex = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                if (nameIndex >= 0 && !cursor.isNull(nameIndex)) displayName = cursor.getString(nameIndex).orEmpty()
                val sizeIndex = cursor.getColumnIndex(OpenableColumns.SIZE)
                if (sizeIndex >= 0 && !cursor.isNull(sizeIndex)) size = cursor.getLong(sizeIndex)
            }
        }
    } catch (_: Exception) {
    }
    if (size < 0L) {
        try {
            resolver.openAssetFileDescriptor(uri, "r")?.use { fd ->
                if (fd.length >= 0L) size = fd.length
            }
        } catch (_: Exception) {
        }
    }
    if (displayName.isBlank()) displayName = uri.lastPathSegment?.substringAfterLast('/').orEmpty()
    displayName = displayName.ifBlank { "file" }
    // The PC takes an extension of 1 to 16 letters or digits, so the end of "Invoice No. 5" is none.
    if (!Regex("[A-Za-z0-9]{1,16}").matches(displayName.substringAfterLast('.', ""))) {
        MimeTypeMap.getSingleton().getExtensionFromMimeType(resolver.getType(uri))?.let { displayName = "${displayName.trimEnd('.', ' ')}.$it" }
    }
    val key = "${uri}#${attachmentSeq.incrementAndGet()}"
    return PickedAttachment(
        key = key,
        name = displayName,
        size = size,
        readBytes = {
            withContext(Dispatchers.IO) {
                try {
                    resolver.openInputStream(uri)?.use { stream -> readLimitedBytes(stream, MAX_ATTACHMENT_BYTES) }
                } catch (_: Exception) {
                    null
                }
            }
        },
    )
}
