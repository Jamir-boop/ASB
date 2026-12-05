package local.asb.companion.ui

import android.content.Context
import android.media.MediaRecorder
import android.os.Build
import java.io.File
import java.util.Locale
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import local.asb.companion.net.AsbApi
import local.asb.companion.net.VoiceReply

/** The longest recording: it stops by itself at 4 min, well under the route's 5 MiB (about 32 kbit/s). */
const val VOICE_MAX_MS = 4 * 60_000L
const val VOICE_PERMISSION_LINE = "Allow the microphone to use voice input."
const val VOICE_NO_SPEECH = "No speech found."
const val VOICE_TRANSCRIBING_LINE = "Transcribing…"
const val VOICE_FAILED_LINE = "Cannot turn the recording into text."

/** The poll period of the recording time and the 4 min stop. */
const val VOICE_TICK_MS = 250L

/** The one recording file in the app's private cache dir; never external storage. */
const val VOICE_FILE = "voice.m4a"

fun voiceFile(dir: File): File = File(dir, VOICE_FILE)

/** Deletes the one recording file: after an upload, a cancel, leaving the screen, and at the next app start. */
fun deleteVoiceFile(dir: File) {
    voiceFile(dir).delete()
}

enum class VoicePhase { Idle, Recording, Transcribing, Note }

/**
 * The pure voice states of the composer: Idle -> Recording -> Transcribing -> Idle, or a Note line. No Android type, so its
 * transitions are tested without a device. Nothing here touches the audio or the text.
 */
data class VoiceState(val phase: VoicePhase = VoicePhase.Idle, val startedAtMs: Long = 0L, val note: String = "") {
    fun start(now: Long): VoiceState = VoiceState(VoicePhase.Recording, now)

    /** The recorded time at [now], never over [VOICE_MAX_MS]. */
    fun elapsedMs(now: Long): Long =
        if (phase == VoicePhase.Recording) (now - startedAtMs).coerceIn(0, VOICE_MAX_MS) else 0L

    fun atLimit(now: Long): Boolean = phase == VoicePhase.Recording && elapsedMs(now) >= VOICE_MAX_MS

    /** Stop or the 4 min limit: only a recording goes to the upload. */
    fun stop(): VoiceState = if (phase == VoicePhase.Recording) VoiceState(VoicePhase.Transcribing) else this

    /** Leaving the screen (back, background, screen off) and Cancel drop the recording. */
    fun drop(): VoiceState = VoiceState()

    fun done(): VoiceState = VoiceState()

    /** A failure or a notice line; an empty text shows [VOICE_FAILED_LINE]. */
    fun note(text: String): VoiceState = VoiceState(VoicePhase.Note, note = text.ifEmpty { VOICE_FAILED_LINE })
}

/** `m:ss` of a recording of [ms]. */
fun voiceTime(ms: Long): String =
    String.format(Locale.US, "%d:%02d", ms / 60_000, (ms / 1_000) % 60)

/**
 * The device side of the mic: permission, one AAC/MP4 file in the private cache, and the upload. The composer asks the
 * permission; a test gives a fake.
 */
interface VoiceAudio {
    /** Deletes a leftover file and starts one recording; throws when the mic is busy. */
    fun start()

    fun stop()

    /** Stops and deletes the recording. */
    fun cancel()

    /** The peak mic input level since the last call, 0 to 32767; 0 when not recording. */
    fun level(): Int

    /** Uploads the recording, deletes it, and gives the text or a failure. */
    suspend fun transcribe(): VoiceReply
}

/** MediaRecorder: AAC in MP4, mono, 16 kHz, about 32 kbit/s, to the one file in [context]'s cache dir. */
class DeviceVoiceAudio(private val context: Context, private val api: AsbApi, private val engine: String) : VoiceAudio {
    private var recorder: MediaRecorder? = null
    private var file: File? = null

    override fun start() {
        cancel()
        val target = voiceFile(context.cacheDir)
        val recorder = newRecorder(context)
        try {
            recorder.setAudioSource(MediaRecorder.AudioSource.MIC)
            recorder.setOutputFormat(MediaRecorder.OutputFormat.MPEG_4)
            recorder.setAudioEncoder(MediaRecorder.AudioEncoder.AAC)
            recorder.setAudioChannels(1)
            recorder.setAudioSamplingRate(16_000)
            recorder.setAudioEncodingBitRate(32_000)
            recorder.setOutputFile(target)
            recorder.prepare()
            recorder.start()
        } catch (cause: Exception) {
            recorder.release()
            target.delete()
            throw cause
        }
        this.recorder = recorder
        file = target
    }

    /** A stop that fails (a too-short clip) leaves no file and no error. */
    override fun stop() {
        val recorder = recorder ?: return
        this.recorder = null
        try {
            recorder.stop()
        } catch (_: RuntimeException) {
            file?.delete()
        } finally {
            recorder.release()
        }
    }

    // A recorder in an error state throws here; the dot then shows silence.
    override fun level(): Int = runCatching { recorder?.maxAmplitude }.getOrNull() ?: 0

    override fun cancel() {
        recorder?.let {
            try { it.stop() } catch (_: RuntimeException) {}
            it.release()
        }
        recorder = null
        file?.delete()
        file = null
    }

    override suspend fun transcribe(): VoiceReply {
        val target = file ?: return VoiceReply.Failed()
        file = null
        return try {
            withContext(Dispatchers.IO) { api.transcribe(engine, target.readBytes()) }
        } catch (_: Exception) {
            VoiceReply.Failed()
        } finally {
            target.delete()
        }
    }

    @Suppress("DEPRECATION")
    private fun newRecorder(context: Context): MediaRecorder =
        if (Build.VERSION.SDK_INT >= 31) MediaRecorder(context) else MediaRecorder()
}
