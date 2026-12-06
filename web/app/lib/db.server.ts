import mysql from "mysql2/promise";

// 数据库配置
const dbConfig: mysql.PoolOptions = {
  host: process.env.DB_HOST || "localhost",
  user: process.env.DB_USER || "root",
  password: process.env.DB_PASSWORD || "",
  database: process.env.DB_NAME || "test",
  port: parseInt(process.env.DB_PORT || "3306"),
  // timezone: "+08:00", // 设置时区为 CMT (China Mountain Time, UTC+8)
  connectionLimit: 10,
  // SSL配置 - 解决安全传输要求
  ssl:
    process.env.DB_SSL_MODE === "true"
      ? {
          rejectUnauthorized: false,
        }
      : undefined,
};

// 创建连接池
const pool = mysql.createPool(dbConfig);

export { pool };

// 辅助函数：执行查询
export async function executeQuery<T = any>(
  query: string,
  params: any[] = [],
): Promise<T[]> {
  try {
    const [rows] = await pool.execute(query, params);
    return rows as T[];
  } catch (error) {
    console.error("Database query error:", error);
    throw error;
  }
}

// 辅助函数：执行单个查询并返回第一个结果
export async function executeQuerySingle<T = any>(
  query: string,
  params: any[] = [],
): Promise<T | null> {
  const results = await executeQuery<T>(query, params);
  return results.length > 0 ? results[0] : null;
}
