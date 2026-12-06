package com.anonymous.stocknative.nativeapp

import com.anonymous.stocknative.nativeapp.core.util.isValidStockCode
import com.anonymous.stocknative.nativeapp.core.util.normalizeStockCode
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class StockCodeUtilsTest {
    @Test
    fun normalize_code_trims_and_lowercases() {
        assertEquals("sz000001", normalizeStockCode("  SZ000001  "))
    }

    @Test
    fun normalize_code_adds_market_prefix_for_plain_codes() {
        assertEquals("sz000001", normalizeStockCode("000001"))
        assertEquals("sh600000", normalizeStockCode("600000"))
        assertEquals("sh688001", normalizeStockCode("688001"))
        assertEquals("bj430047", normalizeStockCode("430047"))
        assertEquals("bj920118", normalizeStockCode("920118"))
        assertEquals("hk01952", normalizeStockCode("1952"))
        assertEquals("hk00700", normalizeStockCode("00700"))
    }

    @Test
    fun normalize_code_pads_prefixed_hk_codes() {
        assertEquals("hk01952", normalizeStockCode("HK1952"))
        assertEquals("hk00700", normalizeStockCode("hk700"))
    }

    @Test
    fun valid_codes_are_accepted() {
        assertTrue(isValidStockCode("sz000001"))
        assertTrue(isValidStockCode("sh600000"))
        assertTrue(isValidStockCode("hk01952"))
        assertTrue(isValidStockCode("bj430047"))
        assertTrue(isValidStockCode("000001"))
        assertTrue(isValidStockCode("600000"))
        assertTrue(isValidStockCode("1952"))
    }

    @Test
    fun invalid_codes_are_rejected() {
        assertFalse(isValidStockCode("abc"))
        assertFalse(isValidStockCode("sh"))
    }
}
