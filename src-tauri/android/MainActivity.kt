package com.hghub.player

import android.os.Bundle
import android.view.View
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

class MainActivity : TauriActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)

    val content = findViewById<View>(android.R.id.content)
    ViewCompat.setOnApplyWindowInsetsListener(content) { view, insets ->
      // 顶部保持边到边，只让页面控件使用 WebView 的安全区。三键导航仍由原生避让。
      val bottom = insets.getInsets(WindowInsetsCompat.Type.navigationBars()).bottom
      view.setPadding(view.paddingLeft, 0, view.paddingRight, bottom)
      insets.inset(0, 0, 0, bottom)
    }
    ViewCompat.requestApplyInsets(content)
  }
}
