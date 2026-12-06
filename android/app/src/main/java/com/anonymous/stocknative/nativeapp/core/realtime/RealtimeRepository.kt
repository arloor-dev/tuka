package com.anonymous.stocknative.nativeapp.core.realtime

import com.anonymous.stocknative.nativeapp.core.model.RealtimePayload
import com.anonymous.stocknative.nativeapp.core.model.StockEntry
import com.anonymous.stocknative.nativeapp.core.model.StockSearchResult

class RealtimeRepository(
    private val quoteClient: RealtimeQuoteClient,
) {
    suspend fun loadRealtime(userId: String, stockCells: List<StockEntry>): RealtimePayload {
        val allStocksData = quoteClient.fetchQuotes(stockCells)
        val statsData = quoteClient.calculateTotalStats(allStocksData)
        return RealtimePayload(
            userId = userId,
            stockCells = stockCells,
            allStocksData = allStocksData,
            statsData = statsData,
        )
    }

    suspend fun searchStockCodes(query: String): List<StockSearchResult> {
        return quoteClient.searchStockCodes(query)
    }
}
