package com.anonymous.stocknative.nativeapp.core.realtime

import com.anonymous.stocknative.nativeapp.core.model.StockEntry
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.Json
import okhttp3.OkHttpClient
import okhttp3.Protocol
import okhttp3.Response
import okhttp3.ResponseBody.Companion.toResponseBody
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Test

class RealtimeQuoteClientTest {
    private val json = Json { ignoreUnknownKeys = true }

    @Test
    fun fetchQuotes_usesYesterdayCloseWhenASharePriceMissing() = runTest {
        val client = RealtimeQuoteClient(
            httpClient = fakeHttpClient { url ->
                when {
                    url.contains("hq.sinajs.cn/list=sh600000") -> buildAShareResponse(
                        code = "sh600000",
                        yesterdayClose = "9.80",
                        currentPrice = "",
                        time = "14:30:00",
                    )

                    else -> error("Unexpected url: $url")
                }
            },
            json = json,
        )

        val quote = client.fetchQuotes(listOf(StockEntry(code = "sh600000"))).single()

        assertNotNull(quote)
        assertEquals(9.8, quote?.price ?: 0.0, 0.0001)
        assertEquals("9.80", quote?.priceFormatted)
        assertEquals("0.00", quote?.changePercent)
    }

    @Test
    fun fetchQuotes_usesYesterdayCloseWhenHKPriceMissing() = runTest {
        val client = RealtimeQuoteClient(
            httpClient = fakeHttpClient { url ->
                when {
                    url.contains("qt.gtimg.cn/q=r_hk00001&fmt=json") -> buildHKQuoteResponse(
                        code = "r_hk00001",
                        yesterdayClose = "80.50",
                        currentPrice = "",
                    )

                    url.contains("hq.sinajs.cn/list=fx_shkdcny") -> "var hq_str_fx_shkdcny=\"USDHKD,0.9100,0,0\";"
                    else -> error("Unexpected url: $url")
                }
            },
            json = json,
        )

        val quote = client.fetchQuotes(listOf(StockEntry(code = "hk00001"))).single()

        assertNotNull(quote)
        assertEquals(80.5, quote?.price ?: 0.0, 0.0001)
        assertEquals("80.50", quote?.priceFormatted)
        assertEquals("0.00", quote?.changePercent)
    }

    @Test
    fun searchStockCodes_filtersAndPrefixesEastmoneySuggestions() = runTest {
        val client = RealtimeQuoteClient(
            httpClient = fakeHttpClient { url ->
                when {
                    url.contains("search-codetable.eastmoney.com/codetable/search/web") -> """
                        {
                          "code": "0",
                          "msg": "Success",
                          "result": [
                            {
                              "code": "000001",
                              "shortName": "平安银行",
                              "market": 0,
                              "securityTypeName": "深A"
                            },
                            {
                              "code": "601318",
                              "shortName": "中国平安",
                              "market": 1,
                              "securityTypeName": "沪A"
                            },
                            {
                              "code": "920239",
                              "shortName": "长虹能源",
                              "market": 0,
                              "securityTypeName": "京A"
                            },
                            {
                              "code": "00700",
                              "shortName": "腾讯控股",
                              "market": 116,
                              "securityTypeName": "港股"
                            },
                            {
                              "code": "BK0925",
                              "shortName": "北交所概念",
                              "market": 90,
                              "securityTypeName": "板块"
                            },
                            {
                              "code": "TME",
                              "shortName": "腾讯音乐",
                              "market": 106,
                              "securityTypeName": "美股"
                            }
                          ]
                        }
                    """.trimIndent()

                    else -> error("Unexpected url: $url")
                }
            },
            json = json,
        )

        val results = client.searchStockCodes("中国平安")

        assertEquals(listOf("sh601318", "sz000001", "bj920239", "hk00700"), results.map { it.code })
        assertEquals("中国平安", results.first().name)
    }

    @Test
    fun searchStockCodes_supportsSciTechBoardSuggestions() = runTest {
        val client = RealtimeQuoteClient(
            httpClient = fakeHttpClient { url ->
                when {
                    url.contains("search-codetable.eastmoney.com/codetable/search/web") -> """
                        {
                          "code": "0",
                          "msg": "Success",
                          "result": [
                            {
                              "code": "688531",
                              "shortName": "日联科技",
                              "market": 1,
                              "securityTypeName": "科创板"
                            }
                          ]
                        }
                    """.trimIndent()

                    else -> error("Unexpected url: $url")
                }
            },
            json = json,
        )

        val results = client.searchStockCodes("日联科技")

        assertEquals(listOf("sh688531"), results.map { it.code })
        assertEquals("日联科技", results.single().name)
    }

    @Test
    fun searchStockCodes_returnsEmptyListWhenSuggestionsDataIsNull() = runTest {
        val client = RealtimeQuoteClient(
            httpClient = fakeHttpClient { url ->
                when {
                    url.contains("search-codetable.eastmoney.com/codetable/search/web") -> """
                        {
                          "code": "0",
                          "msg": "Success",
                          "result": null
                        }
                    """.trimIndent()

                    else -> error("Unexpected url: $url")
                }
            },
            json = json,
        )

        assertEquals(emptyList<String>(), client.searchStockCodes("不存在股票").map { it.code })
    }

    private fun fakeHttpClient(responder: (String) -> String): OkHttpClient {
        return OkHttpClient.Builder()
            .addInterceptor { chain ->
                val request = chain.request()
                Response.Builder()
                    .request(request)
                    .protocol(Protocol.HTTP_1_1)
                    .code(200)
                    .message("OK")
                    .body(responder(request.url.toString()).toResponseBody())
                    .build()
            }
            .build()
    }

    private fun buildAShareResponse(
        code: String,
        yesterdayClose: String,
        currentPrice: String,
        time: String,
    ): String {
        val values = MutableList(32) { "" }
        values[0] = "TEST-A"
        values[1] = yesterdayClose
        values[2] = yesterdayClose
        values[3] = currentPrice
        values[4] = yesterdayClose
        values[5] = yesterdayClose
        values[8] = "1000"
        values[30] = "2026-04-14"
        values[31] = time
        return "var hq_str_${code}=\"${values.joinToString(",")}\";"
    }

    private fun buildHKQuoteResponse(
        code: String,
        yesterdayClose: String,
        currentPrice: String,
    ): String {
        val values = MutableList(61) { "" }
        values[1] = "TEST-HK"
        values[3] = currentPrice
        values[4] = yesterdayClose
        values[30] = "2026-04-14 14:30:00"
        values[33] = yesterdayClose
        values[34] = yesterdayClose
        values[36] = "2000"
        values[60] = "100"
        val payload = values.joinToString(separator = ",", prefix = "[", postfix = "]") { value ->
            "\"$value\""
        }
        return "{\"$code\":$payload}"
    }
}
