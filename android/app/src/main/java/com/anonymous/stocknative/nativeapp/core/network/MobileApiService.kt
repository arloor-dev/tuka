package com.anonymous.stocknative.nativeapp.core.network

import com.anonymous.stocknative.nativeapp.core.model.ApiEnvelope
import com.anonymous.stocknative.nativeapp.core.model.AppReleaseCheckResult
import com.anonymous.stocknative.nativeapp.core.model.BasicResponse
import com.anonymous.stocknative.nativeapp.core.model.LoginRequest
import com.anonymous.stocknative.nativeapp.core.model.LoginResponse
import com.anonymous.stocknative.nativeapp.core.model.MeResponse
import com.anonymous.stocknative.nativeapp.core.model.SaveStocksRequest
import com.anonymous.stocknative.nativeapp.core.model.StockEntry
import com.anonymous.stocknative.nativeapp.core.model.StockRankItem
import retrofit2.http.Body
import retrofit2.http.GET
import retrofit2.http.POST
import retrofit2.http.Query

interface MobileApiService {
    @POST("api/mobile/login")
    suspend fun login(@Body request: LoginRequest): LoginResponse

    @GET("api/mobile/me")
    suspend fun getMe(): MeResponse

    @POST("api/mobile/logout")
    suspend fun logout(): BasicResponse

    @GET("api/mobile/stocks")
    suspend fun getStocks(): ApiEnvelope<List<StockEntry>>

    @POST("api/mobile/stocks")
    suspend fun saveStocks(@Body request: SaveStocksRequest): ApiEnvelope<List<StockEntry>>

    @GET("api/mobile/stock-rank")
    suspend fun getStockRank(
        @Query("date") date: String,
        @Query("distinctCode") distinctCode: Boolean,
        @Query("name") name: String,
    ): ApiEnvelope<List<StockRankItem>>

    @GET("api/mobile/app-release")
    suspend fun checkAppRelease(
        @Query("currentVersion") currentVersion: String,
        @Query("currentVersionCode") currentVersionCode: Int,
    ): ApiEnvelope<AppReleaseCheckResult>
}
