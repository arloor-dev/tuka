package com.anonymous.stocknative.nativeapp.core.data

import android.content.Context

enum class HomeTab(val route: String, val label: String) {
    StockRank("stock_rank", "人气股票"),
    Realtime("realtime", "实时数据"),
    Agent("agent", "AI助手"),
    Settings("settings", "设置"),
}

/** 本机界面偏好，与登录账号无关。 */
class AppPreferences(context: Context) {
    private val prefs = context.applicationContext
        .getSharedPreferences("stock_native_preferences", Context.MODE_PRIVATE)

    var homeTab: HomeTab
        get() {
            val route = prefs.getString("home_tab", null)
            return HomeTab.entries.firstOrNull { it.route == route } ?: HomeTab.Realtime
        }
        set(value) {
            prefs.edit().putString("home_tab", value.route).apply()
        }

    fun selectedProjectId(targetId: String): String =
        prefs.getString("selected_project:$targetId", "") ?: ""

    fun selectedProjectName(targetId: String): String =
        prefs.getString("selected_project_name:$targetId", "") ?: ""

    fun setSelectedProjectId(targetId: String, projectId: String, projectName: String? = null) {
        val idKey = "selected_project:$targetId"
        val nameKey = "selected_project_name:$targetId"
        val editor = prefs.edit()
        if (projectId.isBlank()) {
            editor.remove(idKey).remove(nameKey)
        } else {
            editor.putString(idKey, projectId)
            val cleanedName = projectName?.trim().orEmpty()
            if (cleanedName.isNotEmpty()) {
                editor.putString(nameKey, cleanedName)
            } else if (projectName != null) {
                editor.remove(nameKey)
            }
        }
        editor.apply()
    }
}
