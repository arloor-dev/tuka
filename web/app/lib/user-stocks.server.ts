import { executeQuery, executeQuerySingle } from "~/lib/db.server";
import type { StockEntry } from "~/types/real-time";

export interface UserStock {
  id: number;
  email: string;
  stocks: string;
  update_time: Date;
}

/**
 * 根据用户邮箱获取用户股票列表
 */
export async function getUserStocks(email: string): Promise<StockEntry[]> {
  try {
    const userStock = await executeQuerySingle<UserStock>(
      "SELECT * FROM user_stock WHERE email = ?",
      [email],
    );

    if (!userStock) {
      return [];
    }

    // 解析JSON字符串为股票数组
    const stocksData = JSON.parse(userStock.stocks) as StockEntry[];
    return stocksData || [];
  } catch (error) {
    console.error("获取用户股票列表失败:", error);
    throw new Error("获取用户股票列表失败");
  }
}

/**
 * 保存用户股票列表
 */
export async function saveUserStocks(
  email: string,
  stocks: StockEntry[],
): Promise<void> {
  try {
    const stocksJson = JSON.stringify(stocks);

    // 使用 ON DUPLICATE KEY UPDATE 来处理插入或更新
    await executeQuery(
      `INSERT INTO user_stock (email, stocks, update_time) 
       VALUES (?, ?, NOW()) 
       ON DUPLICATE KEY UPDATE 
       stocks = VALUES(stocks), 
       update_time = NOW()`,
      [email, stocksJson],
    );
  } catch (error) {
    console.error("保存用户股票列表失败:", error);
    throw new Error("保存用户股票列表失败");
  }
}

/**
 * 删除用户股票列表
 */
export async function deleteUserStocks(email: string): Promise<void> {
  try {
    await executeQuery("DELETE FROM user_stock WHERE email = ?", [email]);
  } catch (error) {
    console.error("删除用户股票列表失败:", error);
    throw new Error("删除用户股票列表失败");
  }
}
