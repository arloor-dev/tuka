#!/usr/bin/env node

// 股票排行数据查询测试脚本
// 使用方法: npx tsx test-stock-rank.js

import { fileURLToPath } from "url";
import { dirname, join } from "path";
import { config } from "dotenv";

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

// 加载环境变量
config({ path: join(__dirname, ".env") });

async function testStockRankQuery() {
  try {
    console.log("🔍 开始测试股票排行数据查询...");
    console.log("📋 数据库配置:");
    console.log(`   主机: ${process.env.DB_HOST || "localhost"}`);
    console.log(`   端口: ${process.env.DB_PORT || "3306"}`);
    console.log(`   数据库: ${process.env.DB_NAME || "test"}`);
    console.log(`   用户: ${process.env.DB_USER || "root"}`);
    console.log("");

    // 先测试基础数据库连接
    console.log("🔄 测试数据库连接...");

    // 动态导入数据库模块
    const { executeQuery } = await import("./app/lib/db.server.ts");

    console.log("✅ 数据库模块加载成功");

    // 测试简单查询
    try {
      const testQuery = "SELECT 1 as test";
      const result = await executeQuery(testQuery);
      console.log("✅ 数据库连接成功");
    } catch (dbError) {
      console.error("❌ 数据库连接失败:", dbError.message);
      throw dbError;
    }

    // 检查表是否存在
    console.log("🔄 检查 stock_rank_changes 表是否存在...");
    try {
      const tableCheckQuery = "SHOW TABLES LIKE 'stock_rank_changes'";
      const tableResult = await executeQuery(tableCheckQuery);
      if (tableResult.length === 0) {
        console.log("⚠️ 表 stock_rank_changes 不存在");
        console.log("");
        console.log("💡 请先创建表，参考 STOCK_DATABASE_SCHEMA.md 文件");
        return;
      }
      console.log("✅ 表 stock_rank_changes 存在");
    } catch (tableError) {
      console.error("❌ 检查表失败:", tableError.message);
      throw tableError;
    }

    // 检查表结构
    console.log("🔄 检查表结构...");
    try {
      const structureQuery = "DESCRIBE stock_rank_changes";
      const structure = await executeQuery(structureQuery);
      console.log("✅ 表结构查询成功");
      console.log("📋 表字段:", structure.map((row) => row.Field).join(", "));
    } catch (structError) {
      console.error("❌ 检查表结构失败:", structError.message);
    }

    // 检查数据量
    console.log("🔄 检查数据量...");
    try {
      const countQuery = "SELECT COUNT(*) as total FROM stock_rank_changes";
      const countResult = await executeQuery(countQuery);
      const total = countResult[0]?.total || 0;
      console.log(`📊 表中共有 ${total} 条记录`);

      if (total === 0) {
        console.log("⚠️ 表中没有数据，无法测试查询功能");
        console.log("💡 请先添加一些测试数据");
        return;
      }
    } catch (countError) {
      console.error("❌ 检查数据量失败:", countError.message);
    }

    // 现在测试我们的查询函数
    console.log("🔄 测试股票排行查询函数...");
    const { getStockRankData } = await import("./app/lib/stock-rank.server.ts");

    console.log("✅ 股票排行模块加载成功");

    // 测试查询今天的数据
    console.log("🔄 测试查询今天的股票排行数据（distinctCode=true）...");

    const today = new Date();
    today.setHours(0, 0, 0, 0);

    const endTime = new Date();
    endTime.setHours(23, 59, 59, 999);

    const result1 = await getStockRankData(today, endTime, true);

    console.log("✅ distinctCode=true 查询完成!");
    console.log(`📊 响应状态: ${result1.code}`);
    console.log(`📝 响应消息: ${result1.message}`);
    console.log(`📈 找到 ${result1.data.length} 条股票排行记录（去重）`);

    if (result1.data.length > 0) {
      console.log("📝 示例数据 (前2条):");
      const sample = result1.data.slice(0, 2).map((item) => ({
        market: item.market,
        code: item.code,
        name: item.name,
        current_rank: item.current_rank,
        day_change: item.day_change,
        realtime_data: item.realtime_data ? "JSON解析成功" : "NULL",
        today_posts_count: item.today_posts ? item.today_posts.length : 0,
      }));
      console.log(JSON.stringify(sample, null, 2));
    }

    // 测试 distinctCode=false
    console.log("");
    console.log("🔄 测试查询今天的股票排行数据（distinctCode=false）...");

    const result2 = await getStockRankData(today, endTime, false);

    console.log("✅ distinctCode=false 查询完成!");
    console.log(`📊 响应状态: ${result2.code}`);
    console.log(`📈 找到 ${result2.data.length} 条股票排行记录（包含重复）`);

    if (result1.code === 200 && result2.code === 200) {
      console.log("");
      console.log(`📊 统计对比:`);
      console.log(`   - 去重后记录数: ${result1.data.length}`);
      console.log(`   - 包含重复记录数: ${result2.data.length}`);
      console.log("");
      console.log("🎉 股票排行数据查询测试成功!");
    } else {
      console.log("");
      console.log("⚠️ 查询返回错误状态码");
      if (result1.code !== 200) {
        console.log(`distinctCode=true 错误: ${result1.message}`);
      }
      if (result2.code !== 200) {
        console.log(`distinctCode=false 错误: ${result2.message}`);
      }
    }
  } catch (error) {
    console.error("❌ 股票排行数据查询测试失败:");
    console.error("错误详情:", error.message);

    if (error.message.includes("ER_NO_SUCH_TABLE")) {
      console.log("");
      console.log("💡 提示: 请检查数据库中是否存在表: stock_rank_changes");
      console.log("");
      console.log("参考 STOCK_DATABASE_SCHEMA.md 文件了解正确的表结构");
    }

    if (error.message.includes("Unknown column")) {
      console.log("");
      console.log("💡 提示: 数据库表字段不匹配，请检查以下字段是否存在:");
      console.log("   - market, code, name, calc_time, current_rank");
      console.log(
        "   - ten_minute_change, thirty_minute_change, hour_change, day_change",
      );
      console.log("   - realtime_data, today_posts, today_posts_fetch_err");
      console.log("   - created_at");
    }

    if (error.code === "ER_SECURE_TRANSPORT_REQUIRED") {
      console.log("");
      console.log(
        "💡 提示: 数据库要求SSL连接，请检查.env文件中的DB_SSL_MODE设置",
      );
    }

    if (error.code === "ER_ACCESS_DENIED_ERROR") {
      console.log("");
      console.log("💡 提示: 数据库访问被拒绝，请检查用户名和密码");
    }

    console.log("");
    console.log("请检查:");
    console.log("1. 数据库连接配置");
    console.log("2. 数据库表 stock_rank_changes 是否存在");
    console.log("3. 数据库表结构是否与查询匹配");
    console.log("4. 数据库中是否有测试数据");

    process.exit(1);
  }
}

// 检查是否作为主模块运行
if (import.meta.url === `file://${process.argv[1]}`) {
  testStockRankQuery();
}
