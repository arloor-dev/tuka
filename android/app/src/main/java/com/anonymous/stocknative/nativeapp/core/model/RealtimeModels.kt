package com.anonymous.stocknative.nativeapp.core.model

data class StockHqData(
    val name: String,
    val price: Double,
    val priceFormatted: String,
    val market: String,
    val code: String,
    val priceChange: String,
    val changePercent: String,
    val volume: String,
    val high: String,
    val low: String,
    val date: String,
    val time: String,
    val count: Int? = null,
    val profit: String? = null,
    val positionValue: String? = null,
    val wapHref: String,
    val url: String,
    val weeklyChange: String? = null,
    val monthlyChange: String? = null,
    val hkdCnyRate: String? = null,
    val lotSize: Double? = null,
)

data class StockStats(
    val totalProfit: String,
    val totalPositionValue: String,
    val totalProfitRate: String,
)

data class StockSearchResult(
    val code: String,
    val name: String,
)

data class RealtimePayload(
    val userId: String,
    val stockCells: List<StockEntry>,
    val allStocksData: List<StockHqData?>,
    val statsData: StockStats,
)

data class RateCache(
    val rate: Double,
    val timestamp: Long,
)
