package com.hghub.player

import android.app.Activity
import android.content.ContentValues
import android.media.MediaCodec
import android.media.MediaExtractor
import android.media.MediaFormat
import android.media.MediaMuxer
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import android.util.Log
import androidx.annotation.Keep
import androidx.appcompat.app.AppCompatActivity
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.io.File
import java.io.FileInputStream
import java.nio.ByteBuffer
import java.util.concurrent.Executors

@InvokeArg
@Keep
class SaveVideoArgs {
  lateinit var videoPath: String
  var audioPath: String? = null
  lateinit var fileName: String
  var mime: String = "video/mp4"
  var direct: Boolean = false
}

@TauriPlugin
@Keep
class GalleryExportPlugin(private val activity: Activity) : Plugin(activity) {
  private val worker = Executors.newSingleThreadExecutor()
  private val tag = "GalleryExport"

  override fun onDestroy(activity: AppCompatActivity) {
    worker.shutdown()
  }

  @Command
  fun saveVideo(invoke: Invoke) {
    val args = try {
      invoke.parseArgs(SaveVideoArgs::class.java)
    } catch (error: Exception) {
      invoke.reject(error.message)
      return
    }
    worker.execute {
      try {
        val saved = export(args)
        invoke.resolve(
          JSObject()
            .put("uri", saved.uri.toString())
            .put("name", saved.name)
            .put("mime", saved.mime)
            .put("remuxed", saved.remuxed)
        )
      } catch (error: Exception) {
        Log.e(tag, "saveVideo failed", error)
        invoke.reject(error.message ?: "保存到相册失败")
      }
    }
  }

  private data class Saved(val uri: Uri, val name: String, val mime: String, val remuxed: Boolean)

  private fun export(args: SaveVideoArgs): Saved {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
      throw IllegalStateException("保存到相册需要 Android 10 或更高版本")
    }
    val primary = File(args.videoPath)
    if (!primary.isFile) throw IllegalStateException("导出的文件不存在")
    val baseName = args.fileName.trim().ifEmpty { "HGhub 视频" }
    val secondary = args.audioPath?.takeIf { it.isNotBlank() }?.let(::File)
    if (secondary != null && !secondary.isFile) throw IllegalStateException("导出的音轨文件不存在")
    if (args.direct) {
      val ext = primary.extension.ifEmpty { "mp4" }
      val mime = args.mime.ifBlank { mimeFromExtension(ext) }
      val name = ensureExtension(baseName, ext)
      val uri = insertToGallery(primary, name, mime)
      return Saved(uri, name, mime, false)
    }
    val output = File(activity.cacheDir, "hghub-gallery-${System.nanoTime()}.mp4")
    try {
      remux(primary, secondary, output)
      val name = ensureExtension(baseName, "mp4")
      val uri = insertToGallery(output, name, "video/mp4")
      return Saved(uri, name, "video/mp4", true)
    } catch (error: Exception) {
      Log.e(tag, "remux failed", error)
      if (secondary != null) {
        throw IllegalStateException("无法转换为相册可播放格式：${error.message ?: error.javaClass.simpleName}")
      }
      val ext = primary.extension.ifEmpty { "ts" }
      val mime = mimeFromExtension(ext)
      val name = ensureExtension(baseName, ext)
      val uri = insertToGallery(primary, name, mime)
      return Saved(uri, name, mime, false)
    } finally {
      output.delete()
    }
  }

  private fun mimeFromExtension(extension: String): String = when (extension.lowercase()) {
    "mp4", "m4s" -> "video/mp4"
    "ts" -> "video/mp2t"
    "webm" -> "video/webm"
    "mkv" -> "video/x-matroska"
    "m4a" -> "audio/mp4"
    "mp3" -> "audio/mpeg"
    "aac" -> "audio/aac"
    else -> "video/mp4"
  }

  private fun ensureExtension(name: String, extension: String): String =
    if (name.endsWith(".$extension", ignoreCase = true)) name else "$name.$extension"

  private fun insertToGallery(source: File, name: String, mime: String): Uri {
    val resolver = activity.contentResolver
    val collection = MediaStore.Video.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
    val values = ContentValues().apply {
      put(MediaStore.Video.Media.DISPLAY_NAME, name)
      put(MediaStore.Video.Media.MIME_TYPE, mime)
      put(MediaStore.Video.Media.RELATIVE_PATH, Environment.DIRECTORY_MOVIES + "/HGhub")
      put(MediaStore.Video.Media.IS_PENDING, 1)
    }
    val uri = resolver.insert(collection, values) ?: throw IllegalStateException("无法在相册中创建文件")
    try {
      resolver.openOutputStream(uri)?.use { output ->
        FileInputStream(source).use { input -> input.copyTo(output) }
      } ?: throw IllegalStateException("无法写入相册")
      val completed = ContentValues().apply { put(MediaStore.Video.Media.IS_PENDING, 0) }
      resolver.update(uri, completed, null, null)
      return uri
    } catch (error: Exception) {
      resolver.delete(uri, null, null)
      throw error
    }
  }

  private fun remux(videoFile: File, audioFile: File?, output: File) {
    val primary = MediaExtractor()
    var secondary: MediaExtractor? = null
    var muxer: MediaMuxer? = null
    var started = false
    try {
      primary.setDataSource(videoFile.absolutePath)
      var videoTrack = -1
      var primaryAudio = -1
      for (index in 0 until primary.trackCount) {
        val mime = primary.getTrackFormat(index).getString(MediaFormat.KEY_MIME) ?: continue
        if (videoTrack < 0 && mime.startsWith("video/")) {
          videoTrack = index
        } else if (primaryAudio < 0 && mime.startsWith("audio/")) {
          primaryAudio = index
        }
      }
      if (videoTrack < 0) throw IllegalStateException("导出的文件中没有视频轨")
      var audioTrack = -1
      var audioExtractor: MediaExtractor? = null
      if (primaryAudio >= 0) {
        audioTrack = primaryAudio
      } else if (audioFile != null) {
        val candidate = MediaExtractor()
        candidate.setDataSource(audioFile.absolutePath)
        var found = -1
        for (index in 0 until candidate.trackCount) {
          val mime = candidate.getTrackFormat(index).getString(MediaFormat.KEY_MIME) ?: continue
          if (found < 0 && mime.startsWith("audio/")) found = index
        }
        if (found >= 0) {
          audioExtractor = candidate
          secondary = candidate
          audioTrack = found
        } else {
          candidate.release()
        }
      }
      muxer = MediaMuxer(output.absolutePath, MediaMuxer.OutputFormat.MUXER_OUTPUT_MPEG_4)
      val outVideo = muxer.addTrack(primary.getTrackFormat(videoTrack))
      val outAudio = if (audioTrack >= 0) {
        val format = if (audioExtractor == null) primary.getTrackFormat(audioTrack) else audioExtractor.getTrackFormat(audioTrack)
        muxer.addTrack(format)
      } else {
        -1
      }
      muxer.start()
      started = true
      if (audioExtractor == null) {
        primary.selectTrack(videoTrack)
        if (audioTrack >= 0) primary.selectTrack(audioTrack)
        val mapping = HashMap<Int, Int>()
        mapping[videoTrack] = outVideo
        if (outAudio >= 0) mapping[audioTrack] = outAudio
        copyExtractor(primary, muxer, mapping)
      } else {
        primary.selectTrack(videoTrack)
        audioExtractor.selectTrack(audioTrack)
        copyInterleaved(primary, outVideo, audioExtractor, outAudio, muxer)
      }
      muxer.stop()
      started = false
    } finally {
      if (started) {
        try { muxer?.stop() } catch (_: Exception) {}
      }
      try { muxer?.release() } catch (_: Exception) {}
      primary.release()
      secondary?.release()
    }
  }

  private fun copyExtractor(extractor: MediaExtractor, muxer: MediaMuxer, mapping: Map<Int, Int>) {
    val buffer = ByteBuffer.allocate(CAPACITY)
    val info = MediaCodec.BufferInfo()
    while (true) {
      buffer.clear()
      val size = extractor.readSampleData(buffer, 0)
      if (size < 0) break
      val sampleTime = extractor.sampleTime
      val sampleFlags = extractor.sampleFlags
      val sourceTrack = extractor.sampleTrackIndex
      extractor.advance()
      val target = mapping[sourceTrack] ?: continue
      info.set(0, size, sampleTime, sampleFlags)
      muxer.writeSampleData(target, buffer, info)
    }
  }

  private fun readSample(extractor: MediaExtractor, buffer: ByteBuffer): MediaCodec.BufferInfo? {
    buffer.clear()
    val size = extractor.readSampleData(buffer, 0)
    if (size < 0) return null
    val info = MediaCodec.BufferInfo()
    info.set(0, size, extractor.sampleTime, extractor.sampleFlags)
    extractor.advance()
    return info
  }

  private fun copyInterleaved(
    videoExtractor: MediaExtractor, outVideo: Int,
    audioExtractor: MediaExtractor, outAudio: Int,
    muxer: MediaMuxer
  ) {
    val videoBuffer = ByteBuffer.allocate(CAPACITY)
    val audioBuffer = ByteBuffer.allocate(CAPACITY)
    var video = readSample(videoExtractor, videoBuffer)
    var audio = readSample(audioExtractor, audioBuffer)
    while (video != null || audio != null) {
      if (video != null && (audio == null || video.presentationTimeUs <= audio.presentationTimeUs)) {
        muxer.writeSampleData(outVideo, videoBuffer, video)
        video = readSample(videoExtractor, videoBuffer)
      } else if (audio != null) {
        muxer.writeSampleData(outAudio, audioBuffer, audio)
        audio = readSample(audioExtractor, audioBuffer)
      }
    }
  }

  companion object {
    private const val CAPACITY = 8 * 1024 * 1024
  }
}
