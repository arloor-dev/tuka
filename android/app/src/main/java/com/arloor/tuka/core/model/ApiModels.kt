package com.arloor.tuka.core.model

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.longOrNull
import kotlinx.serialization.json.contentOrNull

@Serializable
data class ApiEnvelope<T>(
    val ok: Boolean,
    val message: String? = null,
    val data: T? = null,
)

@Serializable
data class MobileUser(
    val id: String,
    val userId: String,
    val username: String,
    val email: String,
)

@Serializable
data class LoginRequest(
    val username: String,
    val password: String,
)

@Serializable
data class LoginResponse(
    val ok: Boolean,
    val token: String,
    val user: MobileUser,
)

@Serializable
data class MeResponse(
    val ok: Boolean,
    val user: MobileUser,
    val token: String? = null,
)

@Serializable
data class BasicResponse(
    val ok: Boolean,
    val message: String? = null,
)

@Serializable
data class SaveStocksRequest(
    val stocks: List<StockEntry>,
)

@Serializable
data class StockEntry(
    val code: String,
    val count: Int? = null,
)

@Serializable
data class RealtimeData(
    @SerialName("price")
    val price: Double? = null,
    @SerialName("highest")
    val highest: Double? = null,
    @SerialName("lowest")
    val lowest: Double? = null,
    @SerialName("opening")
    val opening: Double? = null,
    @SerialName("trading_volume")
    val tradingVolume: Double? = null,
    @SerialName("yesterday_close")
    val yesterdayClose: Double? = null,
    @SerialName("unix_timestamp_sec")
    val unixTimestampSec: Long? = null,
    @SerialName("data_time")
    val dataTime: String? = null,
    @SerialName("total_market_capitalization")
    val totalMarketCapitalization: Double? = null,
    @SerialName("float_market_capitalization")
    val floatMarketCapitalization: Double? = null,
    @SerialName("bankuai")
    val bankuai: String? = null,
    @SerialName("region")
    val region: String? = null,
    @SerialName("pe_ratio")
    val peRatio: Double? = null,
    @SerialName("pb_ratio")
    val pbRatio: Double? = null,
    @SerialName("turnover_rate")
    val turnoverRate: Double? = null,
    @SerialName("price_change")
    val priceChange: Double? = null,
    @SerialName("price_change_rate")
    val priceChangeRate: Double? = null,
)

@Serializable
data class Post(
    @SerialName("post_id")
    val postIdRaw: JsonElement,
    @SerialName("post_title")
    val postTitle: String,
    @SerialName("stockbar_code")
    val stockbarCode: String,
    @SerialName("user_nickname")
    val userNickname: String,
    @SerialName("post_click_count")
    val postClickCount: Int = 0,
    @SerialName("post_forward_count")
    val postForwardCount: Int = 0,
    @SerialName("post_comment_count")
    val postCommentCount: Int = 0,
    @SerialName("post_publish_time")
    val postPublishTime: String = "",
    @SerialName("post_last_time")
    val postLastTime: String = "",
    @SerialName("post_type")
    val postType: Int = 0,
    @SerialName("notice_type")
    val noticeType: String? = null,
    @SerialName("post_display_time")
    val postDisplayTime: String = "",
    val url: String? = null,
    @SerialName("post_url")
    val postUrl: String? = null,
    @SerialName("share_url")
    val shareUrl: String? = null,
    @SerialName("post_link")
    val postLink: String? = null,
) {
    val postId: String
        get() = when (postIdRaw) {
            is JsonPrimitive -> postIdRaw.contentOrNull ?: postIdRaw.longOrNull?.toString().orEmpty()
            else -> postIdRaw.toString()
        }
}

@Serializable
data class StockRankItem(
    val market: String,
    val code: String,
    val name: String,
    @SerialName("calc_time")
    val calcTime: String,
    @SerialName("current_rank")
    val currentRank: Int,
    @SerialName("ten_minute_change")
    val tenMinuteChange: Double? = null,
    @SerialName("thirty_minute_change")
    val thirtyMinuteChange: Double? = null,
    @SerialName("hour_change")
    val hourChange: Double? = null,
    @SerialName("day_change")
    val dayChange: Double? = null,
    @SerialName("realtime_data")
    val realtimeData: RealtimeData? = null,
    @SerialName("today_posts")
    val todayPosts: List<Post> = emptyList(),
    @SerialName("today_posts_fetch_err")
    val todayPostsFetchErr: String? = null,
)

@Serializable
data class GithubReleaseAsset(
    val name: String,
    @SerialName("browserDownloadUrl")
    val browserDownloadUrl: String,
    val size: Long,
    @SerialName("contentType")
    val contentType: String? = null,
)

@Serializable
data class AppReleaseCheckResult(
    val currentVersion: String,
    val currentVersionCode: Long? = null,
    val latestVersion: String,
    val latestChannel: String? = null,
    val latestVersionCode: Long? = null,
    val latestTagName: String,
    val releaseName: String,
    val releasePageUrl: String,
    val publishedAt: String? = null,
    val body: String,
    val hasUpdate: Boolean,
    val apkAsset: GithubReleaseAsset? = null,
)
