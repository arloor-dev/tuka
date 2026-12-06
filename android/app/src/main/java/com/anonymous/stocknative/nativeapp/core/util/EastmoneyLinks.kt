package com.anonymous.stocknative.nativeapp.core.util

import com.anonymous.stocknative.nativeapp.core.model.Post
import java.net.URLEncoder
import java.nio.charset.StandardCharsets

const val EASTMONEY_APP_PACKAGE = "com.eastmoney.android.berlin"

private fun normalizeMarket(market: String): String = market.trim().lowercase()
private fun normalizeCode(code: String): String = code.trim()
private fun urlEncode(value: String): String = URLEncoder.encode(value, StandardCharsets.UTF_8.name())

private fun resolveAStockMarketValue(market: String): String? {
    return when (normalizeMarket(market)) {
        "sh", "ss" -> "1"
        "sz" -> "0"
        "hk" -> "116"
        else -> null
    }
}

fun resolveEastmoneyStockQuoteWebUrl(market: String, code: String): String {
    val normalizedMarket = normalizeMarket(market)
    val normalizedCode = normalizeCode(code).lowercase()
    return if (normalizedMarket == "hk") {
        "https://quote.eastmoney.com/hk/$normalizedCode.html"
    } else {
        "https://quote.eastmoney.com/$normalizedMarket$normalizedCode.html"
    }
}

fun resolveEastmoneyStockQuoteAppUrl(market: String, code: String): String? {
    val eastmoneyMarket = resolveAStockMarketValue(market) ?: return null
    val normalizedCode = normalizeCode(code)
    if (normalizedCode.isEmpty()) {
        return null
    }
    val encodedCode = urlEncode(normalizedCode)
    return "dfcf18://stock?market=$eastmoneyMarket&code=$encodedCode"
}

fun resolveEastmoneyPostAppUrl(post: Post): String? {
    val postId = post.postId.trim()
    if (postId.isEmpty()) {
        return null
    }
    val encodedId = urlEncode(postId)
    val postType = 0
    return "dfcf18://gubacontent?postid=$encodedId&posttype=$postType&tocomment=0"
}

fun resolveEastmoneyPostWebUrl(post: Post): String? {
    val directUrl = listOf(post.url, post.postUrl, post.shareUrl, post.postLink)
        .firstOrNull { it?.startsWith("http") == true }
    if (directUrl != null) {
        return directUrl
    }

    val postId = post.postId.trim()
    if (post.stockbarCode.isNotBlank() && postId.isNotBlank()) {
        return "https://guba.eastmoney.com/news,${post.stockbarCode},$postId.html"
    }
    return null
}
