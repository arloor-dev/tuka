import { toZonedTime, format } from "date-fns-tz";

const timeZone = "Asia/Shanghai";
const pattern = "yyyy-MM-dd HH:mm:ss";
function date2String(date: Date): string {
  // 转换为指定时区
  const zonedDate = toZonedTime(date, timeZone);
  console.log("Formatted Date:", zonedDate);
  // 格式化
  const output = format(zonedDate, pattern, { timeZone });
  return output;
}
// npx tsx app/lib/timeutils.ts
console.log("Formatted MySQL Date:", date2String(new Date()));
