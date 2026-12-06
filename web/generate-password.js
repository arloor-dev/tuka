// const bcrypt = require('bcrypt');
import bcrypt from "bcrypt";

async function generatePassword(plainPassword) {
  const saltRounds = 10;
  const hashedPassword = await bcrypt.hash(plainPassword, saltRounds);
  return hashedPassword;
}

// 生成密码示例
async function main() {
  // 从命令行参数获取密码
  const args = process.argv.slice(2);
  
  if (args.length === 0) {
    console.log('使用方法:');
    console.log('  node generate-password.js <password>');
    console.log('  node generate-password.js <password1> <password2> ...');
    console.log('\n示例:');
    console.log('  node generate-password.js mySecurePassword123');
    console.log('\n正在使用默认示例密码...\n');
    
    // 默认示例
    const passwords = [{ username: "user@xxx.com", password: "password" }];
    for (const user of passwords) {
      const hash = await generatePassword(user.password);
      console.log(`Username: ${user.username}`);
      console.log(`Original: ${user.password}`);
      console.log(`Hash: ${hash}`);
      console.log("---");
    }
  } else {
    // 处理命令行参数中的密码
    for (const password of args) {
      const hash = await generatePassword(password);
      console.log(`Raw: ${password}`);
      console.log(`Hash: ${hash}`);
      console.log("---");
    }
  }
}

main().catch(console.error);
