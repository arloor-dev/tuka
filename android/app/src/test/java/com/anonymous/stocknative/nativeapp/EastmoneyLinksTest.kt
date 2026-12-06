package com.anonymous.stocknative.nativeapp

import com.anonymous.stocknative.nativeapp.core.util.resolveEastmoneyStockQuoteAppUrl
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class EastmoneyLinksTest {
    @Test
    fun stock_quote_app_url_supports_a_share_markets() {
        assertEquals("dfcf18://stock?market=1&code=600000", resolveEastmoneyStockQuoteAppUrl("sh", "600000"))
        assertEquals("dfcf18://stock?market=0&code=000001", resolveEastmoneyStockQuoteAppUrl("sz", "000001"))
    }

    @Test
    fun stock_quote_app_url_supports_hk_market() {
        assertEquals("dfcf18://stock?market=116&code=00856", resolveEastmoneyStockQuoteAppUrl("hk", "00856"))
        assertEquals("dfcf18://stock?market=116&code=00856", resolveEastmoneyStockQuoteAppUrl(" HK ", " 00856 "))
    }

    @Test
    fun stock_quote_app_url_returns_null_for_invalid_input() {
        assertNull(resolveEastmoneyStockQuoteAppUrl("us", "AAPL"))
        assertNull(resolveEastmoneyStockQuoteAppUrl("hk", "  "))
    }
}
