package com.anonymous.stocknative.nativeapp.core.realtime

import com.anonymous.stocknative.nativeapp.core.model.RateCache
import com.anonymous.stocknative.nativeapp.core.model.StockEntry
import com.anonymous.stocknative.nativeapp.core.model.StockHqData
import com.anonymous.stocknative.nativeapp.core.model.StockSearchResult
import com.anonymous.stocknative.nativeapp.core.model.StockStats
import com.anonymous.stocknative.nativeapp.core.util.isValidStockCode
import com.anonymous.stocknative.nativeapp.core.util.toFixed
import java.net.URLEncoder
import java.nio.charset.Charset
import java.nio.charset.StandardCharsets
import kotlin.math.max
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import okhttp3.OkHttpClient
import okhttp3.Request

class RealtimeQuoteClient(
    private val httpClient: OkHttpClient,
    private val json: Json,
) {
    @Volatile
    private var hkdCnyRateCache = RateCache(
        rate = 0.8981094795,
        timestamp = 0L,
    )

    suspend fun fetchQuotes(stockEntries: List<StockEntry>): List<StockHqData?> = coroutineScope {
        if (stockEntries.isEmpty()) {
            return@coroutineScope emptyList()
        }

        val aEntries = stockEntries.filter { it.code.startsWith("sh") || it.code.startsWith("sz") || it.code.startsWith("bj") }
        val hkEntries = stockEntries.filter { it.code.startsWith("hk") }

        val aDeferred = async { fetchAStocks(aEntries) }
        val hkDeferred = async { fetchHKStocks(hkEntries) }

        val map = mutableMapOf<String, StockHqData?>()
        map.putAll(aDeferred.await())
        map.putAll(hkDeferred.await())

        stockEntries.map { entry ->
            map[entry.code.lowercase()]
        }
    }

    fun calculateTotalStats(stocksData: List<StockHqData?>): StockStats {
        val totalProfit = stocksData.sumOf { it?.profit?.toDoubleOrNull() ?: 0.0 }
        val totalPositionValue = stocksData.sumOf { it?.positionValue?.toDoubleOrNull() ?: 0.0 }
        val totalProfitRate = if (totalPositionValue != 0.0 && (totalPositionValue - totalProfit) != 0.0) {
            (totalProfit / (totalPositionValue - totalProfit)) * 100.0
        } else {
            0.0
        }

        return StockStats(
            totalProfit = toFixed(totalProfit, 1),
            totalPositionValue = toFixed(totalPositionValue, 0),
            totalProfitRate = toFixed(totalProfitRate, 2),
        )
    }

    suspend fun searchStockCodes(query: String): List<StockSearchResult> {
        val normalizedQuery = query.trim()
        if (normalizedQuery.isBlank()) {
            return emptyList()
        }

        // 与 stock-vite 服务端保持一致：searchapi.eastmoney.com 已部署 TLS 指纹风控
        // （对部分客户端返回陈旧 JSONP 假响应），统一改用 search-codetable 端点。
        val encodedQuery = URLEncoder.encode(normalizedQuery, StandardCharsets.UTF_8.name())
        val text = requestText(
            url = "https://search-codetable.eastmoney.com/codetable/search/web" +
                "?client=web&clientType=webSuggest&clientVersion=lastest" +
                "&keyword=$encodedQuery&pageIndex=1&pageSize=10&securityFilter=",
            headers = mapOf("Referer" to "https://www.eastmoney.com/"),
        )

        val data = json.parseToJsonElement(text)
            .jsonObject["result"] as? JsonArray
            ?: return emptyList()

        return data
            .mapNotNull { item -> (item as? JsonObject)?.let(::parseStockSearchResult) }
            .distinctBy { it.code }
            .sortedWith(compareBy<StockSearchResult> { if (it.name == normalizedQuery) 0 else 1 })
            .take(5)
    }

    private suspend fun fetchAStocks(entries: List<StockEntry>): Map<String, StockHqData?> {
        if (entries.isEmpty()) {
            return emptyMap()
        }

        val codes = entries.map { it.code.lowercase() }
        return try {
            val text = requestText(
                url = "https://hq.sinajs.cn/list=${codes.joinToString(",")}",
                headers = mapOf("Referer" to "http://finance.sina.com.cn/"),
                charsetName = "GBK",
            )

            entries.associate { entry ->
                val code = entry.code.lowercase()
                val regex = Regex("var hq_str_${Regex.escape(code)}=\"([^\"]*)\"")
                val data = regex.find(text)?.groupValues?.getOrNull(1)
                val parsed = if (data.isNullOrBlank()) {
                    null
                } else {
                    parseAStockData(code, data, entry.count)
                }
                code to parsed
            }
        } catch (_: Exception) {
            entries.associate { it.code.lowercase() to null }
        }
    }

    private suspend fun parseAStockData(stockCode: String, data: String, count: Int?): StockHqData? {
        return withContext(Dispatchers.IO) {
            val market = stockCode.substring(0, 2)
            val code = stockCode.substring(2)
            val values = data.split(",")
            if (values.size < 32) {
                return@withContext null
            }

            val yesterdayClose = values[2].toDoubleOrNull() ?: return@withContext null
            val currentPriceRaw = values[3].toDoubleOrNull()
            var currentPrice = currentPriceRaw ?: yesterdayClose

            val time = values[31]
            if (currentPriceRaw != null && currentPrice == 0.0 && time.isNotBlank()) {
                val timeParts = time.split(":")
                if (timeParts.size == 3) {
                    val hour = timeParts[0].toIntOrNull() ?: 0
                    val minute = timeParts[1].toIntOrNull() ?: 0
                    val timeInMinutes = hour * 60 + minute
                    if (timeInMinutes in 510..565) {
                        currentPrice = yesterdayClose
                    }
                }
            }

            val isEtfStyle = code.startsWith("5") || code.startsWith("15") || code.startsWith("16")
            val priceChange = if (isEtfStyle) {
                toFixed(currentPrice - yesterdayClose, 3)
            } else {
                toFixed(currentPrice - yesterdayClose, 2)
            }
            val changePercent = if (yesterdayClose == 0.0) {
                "0.00"
            } else {
                toFixed(((currentPrice - yesterdayClose) / yesterdayClose) * 100.0, 2)
            }

            val profit = if (count != null && currentPrice != 0.0) {
                val raw = priceChange.toDoubleOrNull()?.times(count) ?: 0.0
                if (isEtfStyle) toFixed(raw, 1) else toFixed(raw, 0)
            } else {
                null
            }

            val positionValue = if (count != null && currentPrice != 0.0) {
                toFixed(currentPrice * count, 2)
            } else {
                null
            }

            StockHqData(
                name = values[0],
                price = currentPrice,
                priceFormatted = if (isEtfStyle) toFixed(currentPrice, 3) else toFixed(currentPrice, 2),
                market = market,
                code = code,
                priceChange = priceChange,
                changePercent = changePercent,
                volume = values[8],
                high = values[4],
                low = values[5],
                date = values[30],
                time = values[31],
                count = count,
                profit = profit,
                positionValue = positionValue,
                lotSize = 100.0,
                wapHref = "https://wap.eastmoney.com/quote/stock/${if (market == "sz") "0" else "1"}.$code.html",
                url = "https://quote.eastmoney.com/$market$code.html",
            )
        }
    }

    private suspend fun fetchHKStocks(entries: List<StockEntry>): Map<String, StockHqData?> {
        if (entries.isEmpty()) {
            return emptyMap()
        }

        return try {
            val requestCodes = entries.joinToString(",") { "r_${it.code.lowercase()}" }
            val text = requestText(
                url = "https://qt.gtimg.cn/q=$requestCodes&fmt=json",
                headers = mapOf("Referer" to "http://stockhtm.finance.qq.com"),
                charsetName = "GBK",
            )

            val root = json.parseToJsonElement(text).jsonObject
            val hkdRate = fetchHKDCNYRate()

            entries.associate { entry ->
                val key = "r_${entry.code.lowercase()}"
                val valueArray = root[key]?.jsonArray
                val parsed = if (valueArray == null) {
                    null
                } else {
                    parseHKStockData(entry, valueArray, hkdRate)
                }
                entry.code.lowercase() to parsed
            }
        } catch (_: Exception) {
            entries.associate { it.code.lowercase() to null }
        }
    }

    private fun parseHKStockData(
        entry: StockEntry,
        values: JsonArray,
        hkdRate: Double,
    ): StockHqData? {
        val market = "hk"
        val code = entry.code.lowercase().removePrefix("hk")

        val yesterdayClose = values.getString(4)?.toDoubleOrNull() ?: return null
        val currentPrice = values.getString(3)?.toDoubleOrNull() ?: yesterdayClose
        val priceChangeValue = currentPrice - yesterdayClose
        val priceChange = toFixed(priceChangeValue, 2)
        val changePercent = if (yesterdayClose == 0.0) {
            "0.00"
        } else {
            toFixed((priceChangeValue / yesterdayClose) * 100.0, 2)
        }

        val count = entry.count
        val profit = if (count != null && currentPrice != 0.0) {
            toFixed(priceChangeValue * count * hkdRate, 0)
        } else {
            null
        }
        val positionValue = if (count != null && currentPrice != 0.0) {
            toFixed(currentPrice * count * hkdRate, 2)
        } else {
            null
        }

        val dateTime = values.getString(30).orEmpty().split(" ")
        val date = dateTime.getOrNull(0).orEmpty()
        val time = dateTime.getOrNull(1).orEmpty()

        return StockHqData(
            name = values.getString(1).orEmpty(),
            price = currentPrice,
            priceFormatted = toFixed(currentPrice, 2),
            market = market,
            code = code,
            priceChange = priceChange,
            changePercent = changePercent,
            volume = values.getString(36).orEmpty(),
            high = values.getString(33).orEmpty(),
            low = values.getString(34).orEmpty(),
            date = date,
            time = time,
            count = count,
            profit = profit,
            positionValue = positionValue,
            hkdCnyRate = toFixed(hkdRate, 4),
            lotSize = values.getString(60)?.toDoubleOrNull(),
            wapHref = "https://wap.eastmoney.com/quote/stock/116.$code.html",
            url = "https://quote.eastmoney.com/hk/$code.html",
        )
    }

    private fun parseStockSearchResult(item: JsonObject): StockSearchResult? {
        val rawCode = item.getString("code")?.trim()?.lowercase().orEmpty()
        val name = item.getString("shortName")?.trim().orEmpty()
        val marketNumber = item.getString("market")?.trim().orEmpty()
        val securityTypeName = item.getString("securityTypeName")?.trim().orEmpty()
        if (rawCode.isBlank() || name.isBlank()) {
            return null
        }

        val market = when {
            securityTypeName == "京A" -> "bj"
            securityTypeName == "港股" || marketNumber == "116" -> "hk"
            securityTypeName == "沪A" || securityTypeName == "科创板" -> "sh"
            securityTypeName == "深A" || securityTypeName == "创业板" -> "sz"
            else -> null
        } ?: return null

        val fullCode = "$market$rawCode"
        if (!isValidStockCode(fullCode)) {
            return null
        }
        return StockSearchResult(
            code = fullCode,
            name = name,
        )
    }

    private suspend fun fetchHKDCNYRate(): Double {
        val now = System.currentTimeMillis()
        val expiryMs = 5 * 60 * 1000L
        val cached = hkdCnyRateCache
        if (cached.timestamp != 0L && (now - cached.timestamp) < expiryMs) {
            return cached.rate
        }

        return try {
            val text = requestText(
                url = "http://hq.sinajs.cn/list=fx_shkdcny",
                headers = mapOf("Referer" to "http://finance.sina.com.cn/"),
                charsetName = "GBK",
            )
            val match = Regex("var hq_str_fx_shkdcny=\"[^,]*,([^,]*),").find(text)
            val parsed = match?.groupValues?.getOrNull(1)?.toDoubleOrNull()
            if (parsed != null && parsed.isFinite() && parsed > 0.0) {
                hkdCnyRateCache = RateCache(rate = parsed, timestamp = now)
                parsed
            } else {
                max(cached.rate, 0.0)
            }
        } catch (_: Exception) {
            max(cached.rate, 0.0)
        }
    }

    private suspend fun requestText(
        url: String,
        headers: Map<String, String> = emptyMap(),
        charsetName: String = "UTF-8",
    ): String = withContext(Dispatchers.IO) {
        val requestBuilder = Request.Builder().url(url)
        headers.forEach { (key, value) ->
            requestBuilder.header(key, value)
        }

        val response = httpClient.newCall(requestBuilder.build()).execute()
        response.use { resp ->
            if (!resp.isSuccessful) {
                throw IllegalStateException("Request failed: ${resp.code}")
            }
            val bytes = resp.body?.bytes() ?: ByteArray(0)
            String(bytes, Charset.forName(charsetName))
        }
    }

    private fun JsonArray.getString(index: Int): String? {
        return getOrNull(index)?.jsonPrimitive?.contentOrNull
    }

    private fun JsonObject.getString(key: String): String? {
        return get(key)?.jsonPrimitive?.contentOrNull
    }
}
