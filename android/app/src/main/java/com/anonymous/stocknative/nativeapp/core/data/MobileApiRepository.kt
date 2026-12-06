package com.anonymous.stocknative.nativeapp.core.data

import com.anonymous.stocknative.nativeapp.core.model.ApiEnvelope
import com.anonymous.stocknative.nativeapp.core.model.AppReleaseCheckResult
import com.anonymous.stocknative.nativeapp.core.model.LoginRequest
import com.anonymous.stocknative.nativeapp.core.model.MeResponse
import com.anonymous.stocknative.nativeapp.core.model.MobileUser
import com.anonymous.stocknative.nativeapp.core.model.SaveStocksRequest
import com.anonymous.stocknative.nativeapp.core.model.StockEntry
import com.anonymous.stocknative.nativeapp.core.model.StockRankItem
import com.anonymous.stocknative.nativeapp.core.network.ApiException
import com.anonymous.stocknative.nativeapp.core.network.MobileApiService
import java.io.IOException
import kotlinx.coroutines.CancellationException
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import retrofit2.HttpException

class MobileApiRepository(
    private val apiService: MobileApiService,
    private val json: Json,
) {
    suspend fun login(username: String, password: String): Pair<String, MobileUser> {
        return safeApiCall {
            val response = apiService.login(
                LoginRequest(
                    username = username.trim(),
                    password = password,
                )
            )
            if (!response.ok) {
                throw ApiException("登录失败")
            }
            response.token to response.user
        }
    }

    suspend fun getMe(): MeResponse {
        return safeApiCall {
            val response = apiService.getMe()
            if (!response.ok) {
                throw ApiException("鉴权失败")
            }
            response
        }
    }

    suspend fun logout() {
        safeApiCall {
            apiService.logout()
            Unit
        }
    }

    suspend fun getStocks(): List<StockEntry> {
        return safeApiCall {
            unwrapEnvelope(apiService.getStocks()) ?: emptyList()
        }
    }

    suspend fun saveStocks(stocks: List<StockEntry>): List<StockEntry> {
        return safeApiCall {
            unwrapEnvelope(apiService.saveStocks(SaveStocksRequest(stocks))) ?: emptyList()
        }
    }

    suspend fun getStockRank(
        date: String,
        distinctCode: Boolean,
        name: String,
    ): List<StockRankItem> {
        return safeApiCall {
            unwrapEnvelope(apiService.getStockRank(date, distinctCode, name)) ?: emptyList()
        }
    }

    suspend fun checkAppRelease(
        currentVersion: String,
        currentVersionCode: Int,
    ): AppReleaseCheckResult {
        return safeApiCall {
            val envelope = apiService.checkAppRelease(currentVersion, currentVersionCode)
            if (!envelope.ok) {
                throw ApiException(envelope.message ?: "检查更新失败")
            }
            envelope.data ?: throw ApiException("检查更新响应为空")
        }
    }

    private fun <T> unwrapEnvelope(envelope: ApiEnvelope<T>): T? {
        if (!envelope.ok) {
            throw ApiException(envelope.message ?: "请求失败")
        }
        return envelope.data
    }

    private suspend fun <T> safeApiCall(block: suspend () -> T): T {
        return try {
            block()
        } catch (error: CancellationException) {
            throw error
        } catch (error: ApiException) {
            throw error
        } catch (error: HttpException) {
            throw ApiException(parseHttpErrorMessage(error), error, statusCode = error.code())
        } catch (error: IOException) {
            throw ApiException("网络请求失败", error)
        } catch (error: Exception) {
            throw ApiException(error.message ?: "请求失败", error)
        }
    }

    private fun parseHttpErrorMessage(error: HttpException): String {
        val body = error.response()?.errorBody()?.string().orEmpty()
        if (body.isNotBlank()) {
            runCatching {
                val parsed = json.parseToJsonElement(body).jsonObject
                parsed["message"]?.jsonPrimitive?.content
            }.getOrNull()?.let { msg ->
                if (msg.isNotBlank()) {
                    return msg
                }
            }
        }
        return error.message() ?: "请求失败(${error.code()})"
    }
}
