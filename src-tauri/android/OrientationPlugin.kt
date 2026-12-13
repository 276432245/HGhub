package com.hghub.player

import android.app.Activity
import android.content.pm.ActivityInfo
import android.graphics.Color
import android.view.View
import androidx.annotation.Keep
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.Plugin

@InvokeArg
@Keep
class OrientationArgs {
  var landscape: Boolean = false
}

@InvokeArg
@Keep
class ImmersiveArgs {
  var immersive: Boolean = false
}

@InvokeArg
@Keep
class SystemBarColorArgs {
  var color: String = ""
}

@TauriPlugin
@Keep
class OrientationPlugin(private val activity: Activity) : Plugin(activity) {
  private var previousOrientation: Int? = null

  @Command
  fun setOrientation(invoke: Invoke) {
    val args = try {
      invoke.parseArgs(OrientationArgs::class.java)
    } catch (error: Exception) {
      invoke.reject(error.message)
      return
    }
    activity.runOnUiThread {
      try {
        val insets = WindowCompat.getInsetsController(activity.window, activity.window.decorView)
        if (args.landscape) {
          if (previousOrientation == null) previousOrientation = activity.requestedOrientation
          activity.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
          insets.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
          insets.hide(WindowInsetsCompat.Type.systemBars())
        } else if (previousOrientation != null) {
          activity.requestedOrientation = previousOrientation!!
          previousOrientation = null
          insets.show(WindowInsetsCompat.Type.systemBars())
        }
        invoke.resolve()
      } catch (error: Exception) {
        invoke.reject(error.message)
      }
    }
  }

  /** 沉浸播放：与屏幕方向解耦，竖屏视频全屏同样收起系统栏。 */
  @Command
  fun setImmersive(invoke: Invoke) {
    val args = try {
      invoke.parseArgs(ImmersiveArgs::class.java)
    } catch (error: Exception) {
      invoke.reject(error.message)
      return
    }
    activity.runOnUiThread {
      try {
        val insets = WindowCompat.getInsetsController(activity.window, activity.window.decorView)
        if (args.immersive) {
          insets.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
          insets.hide(WindowInsetsCompat.Type.systemBars())
        } else {
          insets.show(WindowInsetsCompat.Type.systemBars())
        }
        invoke.resolve()
      } catch (error: Exception) {
        invoke.reject(error.message)
      }
    }
  }

  @Command
  fun setSystemBarColor(invoke: Invoke) {
    val args = try {
      invoke.parseArgs(SystemBarColorArgs::class.java)
    } catch (error: Exception) {
      invoke.reject(error.message)
      return
    }
    val color = try {
      Color.parseColor(args.color)
    } catch (error: IllegalArgumentException) {
      invoke.reject("颜色格式无效：${args.color}")
      return
    }
    activity.runOnUiThread {
      try {
        // 状态栏/导航栏留白由内容视图的背景绘制，默认取主题固定底色（浅色主题下恒为白）。
        activity.findViewById<View>(android.R.id.content).setBackgroundColor(color)
        val insets = WindowCompat.getInsetsController(activity.window, activity.window.decorView)
        val light = Color.luminance(color) > 0.5f
        insets.isAppearanceLightStatusBars = light
        insets.isAppearanceLightNavigationBars = light
        invoke.resolve()
      } catch (error: Exception) {
        invoke.reject(error.message)
      }
    }
  }
}
