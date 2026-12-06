import { executeQuery } from "./db.server";
import type {
  StockData,
  RealtimeData,
  Post,
  ApiResponse,
} from "../types/stock";

/**
 * 格式化日期时间为MySQL查询格式
 */
function formatDateTimeForMySQL(date: Date): string {
  const year = date.getFullYear();
  const month = String(date.getMonth() + 1).padStart(2, "0");
  const day = String(date.getDate()).padStart(2, "0");
  const hours = String(date.getHours()).padStart(2, "0");
  const minutes = String(date.getMinutes()).padStart(2, "0");
  const seconds = String(date.getSeconds()).padStart(2, "0");
  return `${year}-${month}-${day} ${hours}:${minutes}:${seconds}`;
}

/**
 * 数据库记录接口 - 对应 stock_rank_changes 表结构
 */
interface StockRankChangeDB {
  market: string;
  code: string;
  name: string;
  calc_time: string | Date; // 可能是字符串或Date对象
  current_rank: number;
  ten_minute_change: number;
  thirty_minute_change: number;
  hour_change: number;
  day_change: number;
  realtime_data: string | null;
  today_posts: string | null;
  today_posts_fetch_err: string | null;
  created_at: Date;
}

/**
 * 从数据库获取股票排行数据 - 基于原始Rust实现
 * @param startTime 开始时间
 * @param endTime 结束时间
 * @param distinctCode 是否去重股票代码（按最新记录）
 */
export async function getStockRankData(
  startTime: Date,
  endTime: Date,
  distinctCode: boolean = true,
): Promise<ApiResponse> {
  try {
    const startTimeStr = formatDateTimeForMySQL(startTime);
    const endTimeStr = formatDateTimeForMySQL(endTime);

    let query: string;
    const params: any[] = [startTimeStr, endTimeStr];

    if (distinctCode) {
      // 当 distinctCode 为 true 时，使用窗口函数按 code 分组取最新记录
      query = `
        SELECT
          market,
          code,
          name,
          calc_time,
          current_rank,
          ten_minute_change,
          thirty_minute_change,
          hour_change,
          day_change,
          realtime_data,
          today_posts,
          today_posts_fetch_err,
          created_at
        FROM
        (
          SELECT
            market,
            code,
            name,
            calc_time,
            current_rank,
            ten_minute_change,
            thirty_minute_change,
            hour_change,
            day_change,
            realtime_data,
            today_posts,
            today_posts_fetch_err,
            created_at,
            ROW_NUMBER() OVER (PARTITION BY code ORDER BY id DESC) AS row_num 
          FROM
            stock_rank_changes 
          WHERE
            created_at BETWEEN ? AND ?
          ORDER BY
            created_at DESC
        ) aa 
        WHERE
          row_num = 1
      `;
    } else {
      // 当 distinctCode 为 false 时，直接查询所有记录
      query = `
        SELECT 
          market,
          code,
          name,
          calc_time,
          current_rank,
          ten_minute_change,
          thirty_minute_change,
          hour_change,
          day_change,
          realtime_data,
          today_posts,
          today_posts_fetch_err,
          created_at
        FROM 
          stock_rank_changes 
        WHERE 
          created_at BETWEEN ? AND ? 
        ORDER BY 
          created_at DESC
      `;
    }

    // 执行查询
    const records = await executeQuery<StockRankChangeDB>(query, params);

    // 处理结果，转换为StockData格式（与Rust版本逻辑相同）
    const resultData: StockData[] = records.map((record) => {
      // 解析 today_posts JSON 字符串
      let today_posts: Post[] = [];
      if (record.today_posts) {
        try {
          const parsed = JSON.parse(record.today_posts);
          today_posts = parsed || [];
        } catch (err) {
          console.warn("Failed to parse today_posts JSON:", err);
          today_posts = [];
        }
      }

      // 解析 realtime_data JSON 字符串
      let realtime_data: RealtimeData | null = null;
      if (record.realtime_data) {
        try {
          const parsed = JSON.parse(record.realtime_data);
          realtime_data = {
            price: parsed.price || 0,
            highest: parsed.highest || 0,
            lowest: parsed.lowest || 0,
            opening: parsed.opening || 0,
            trading_volume: parsed.trading_volume || 0,
            yesterday_close: parsed.yesterday_close || 0,
            unix_timestamp_sec: parsed.unix_timestamp_sec || 0,
            data_time: parsed.data_time || "",
            total_market_capitalization:
              parsed.total_market_capitalization || 0,
            float_market_capitalization:
              parsed.float_market_capitalization || 0,
            bankuai: parsed.bankuai || "",
            region: parsed.region || "",
            pe_ratio: parsed.pe_ratio || 0,
            pb_ratio: parsed.pb_ratio || 0,
            turnover_rate: parsed.turnover_rate || 0,
            price_change: parsed.price_change || 0,
            price_change_rate: parsed.price_change_rate || 0,
          };
        } catch (err) {
          console.warn(
            "Failed to parse realtime_data JSON:",
            err,
            record.realtime_data,
          );
          realtime_data = {
            price: 0,
            highest: 0,
            lowest: 0,
            opening: 0,
            trading_volume: 0,
            yesterday_close: 0,
            unix_timestamp_sec: 0,
            data_time: "",
            total_market_capitalization: 0,
            float_market_capitalization: 0,
            bankuai: "",
            region: "",
            pe_ratio: 0,
            pb_ratio: 0,
            turnover_rate: 0,
            price_change: 0,
            price_change_rate: 0,
          };
        }
      } else {
        // 如果 realtime_data 为空，创建默认对象
        realtime_data = {
          price: 0,
          highest: 0,
          lowest: 0,
          opening: 0,
          trading_volume: 0,
          yesterday_close: 0,
          unix_timestamp_sec: 0,
          data_time: "",
          total_market_capitalization: 0,
          float_market_capitalization: 0,
          bankuai: "",
          region: "",
          pe_ratio: 0,
          pb_ratio: 0,
          turnover_rate: 0,
          price_change: 0,
          price_change_rate: 0,
        };
      }

      return {
        market: record.market,
        code: record.code,
        name: record.name,
        calc_time:
          record.calc_time instanceof Date
            ? formatDateTimeForMySQL(record.calc_time)
            : String(record.calc_time || ""),
        current_rank: record.current_rank,
        ten_minute_change: record.ten_minute_change,
        thirty_minute_change: record.thirty_minute_change,
        hour_change: record.hour_change,
        day_change: record.day_change,
        realtime_data,
        today_posts,
        today_posts_fetch_err: record.today_posts_fetch_err,
      };
    });

    return {
      code: 200,
      message: "success",
      data: resultData,
    };
  } catch (error) {
    console.error("Database query error in getStockRankData:", error);
    return {
      code: 500,
      message: `数据库查询失败: ${error instanceof Error ? error.message : "未知错误"}`,
      data: [],
    };
  }
}
