#!/usr/bin/env node

// 数据库连接测试脚本
// 使用方法: node test-db-connection.js

import { fileURLToPath } from "url";
import { dirname, join } from "path";
import { config } from "dotenv";

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

// 加载环境变量
config({ path: join(__dirname, ".env") });

async function testConnection() {
  try {
    console.log("🔍 开始测试数据库连接...");
    console.log("📋 数据库配置:");
    console.log(`   主机: ${process.env.DB_HOST || "localhost"}`);
    console.log(`   端口: ${process.env.DB_PORT || "3306"}`);
    console.log(`   数据库: ${process.env.DB_NAME || "test"}`);
    console.log(`   用户: ${process.env.DB_USER || "root"}`);
    console.log(`   SSL模式: ${process.env.DB_SSL_MODE || "true"}`);
    console.log("");

    // 动态导入数据库模块
    const { getUserStocks } = await import("./app/lib/user-stocks.server.js");

    console.log("✅ 数据库模块加载成功");

    // 测试查询
    console.log("🔄 测试查询用户股票数据...");
    const stocks = await getUserStocks("admin@x.com");
    console.log("✅ 查询成功!");
    console.log(`📊 找到 ${stocks.length} 条股票记录`);

    if (stocks.length > 0) {
      console.log("📝 示例数据:");
      console.log(JSON.stringify(stocks.slice(0, 3), null, 2));
    }

    console.log("");
    console.log("🎉 数据库连接测试成功!");
  } catch (error) {
    console.error("❌ 数据库连接测试失败:");
    console.error("错误详情:", error.message);

    if (error.code === "ER_SECURE_TRANSPORT_REQUIRED") {
      console.log("");
      console.log("💡 解决建议:");
      console.log("   1. 在 .env 文件中设置: DB_SSL_MODE=true");
      console.log("   2. 查看 MYSQL_SSL_CONFIG.md 获取详细配置说明");
    }

    process.exit(1);
  }
}

// 如果直接运行此脚本
if (import.meta.url === `file://${process.argv[1]}`) {
  testConnection();
}
