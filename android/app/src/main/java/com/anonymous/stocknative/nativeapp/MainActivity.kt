package com.anonymous.stocknative.nativeapp

import android.content.Intent
import android.os.Bundle
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import com.anonymous.stocknative.nativeapp.ui.StockNativeApp
import com.anonymous.stocknative.nativeapp.ui.StockNativeTheme

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        val container = (application as StockNativeApplication).appContainer
        handleConnectIntent(intent)

        setContent {
            StockNativeTheme {
                StockNativeApp(container = container)
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleConnectIntent(intent)
    }

    private fun handleConnectIntent(intent: Intent?) {
        val raw = intent?.dataString ?: return
        if (!raw.lowercase().startsWith("tuka://connect")) return
        val container = (application as StockNativeApplication).appContainer
        val imported = container.tukaTargetStore.importConnectUri(raw, makeActive = true)
        if (imported != null) {
            intent.data = null // An Activity recreation must not consume the QR again.
            Toast.makeText(this, "已切换到 Tuka 目标：${imported.name}", Toast.LENGTH_SHORT).show()
        }
    }
}
