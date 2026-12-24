package com.arloor.tuka.core.realtime

import com.arloor.tuka.core.model.RealtimePayload
import com.arloor.tuka.core.model.StockEntry
import com.arloor.tuka.core.model.StockSearchResult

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
