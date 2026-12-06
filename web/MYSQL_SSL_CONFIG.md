# MySQL SSL 连接配置说明

## 错误说明

如果您遇到以下错误：

```
code: 'ER_SECURE_TRANSPORT_REQUIRED',
errno: 3159,
sqlMessage: 'Connections using insecure transport are prohibited while --require_secure_transport=ON.'
```

这表明您的 MySQL 服务器启用了安全传输要求，需要使用 SSL 连接。

## 解决方案

### 1. 配置环境变量

创建 `.env` 文件并添加以下配置：

```env
# 基本数据库配置
DB_HOST=localhost
DB_USER=root
DB_PASSWORD=your_password
DB_NAME=test
DB_PORT=3306

# SSL配置
DB_SSL_MODE=true
```

### 2. SSL 配置选项说明

- **DB_SSL_MODE**:
  - `true` (默认): 启用 SSL 连接
  - `false`: 禁用 SSL 连接（仅用于本地开发）

### 3. 不同环境的配置建议

#### 本地开发环境

如果您的本地 MySQL 不需要 SSL，可以设置：

```env
DB_SSL_MODE=false
```

#### 云数据库环境 (如阿里云 RDS、腾讯云等)

```env
DB_SSL_MODE=true
```

#### 生产环境 (有正式 SSL 证书)

```env
DB_SSL_MODE=true
```

### 4. MySQL 服务器 SSL 配置

如果您是 MySQL 管理员，也可以在服务器端调整 SSL 要求：

#### 临时禁用 SSL 要求 (不推荐用于生产)

```sql
SET GLOBAL require_secure_transport = OFF;
```

#### 永久配置 (修改 my.cnf)

```ini
[mysqld]
require_secure_transport = OFF
```

### 5. 验证 SSL 连接

您可以使用以下 SQL 查询验证连接是否使用 SSL：

```sql
SHOW STATUS LIKE 'Ssl_cipher';
```

如果返回非空值，说明正在使用 SSL 连接。

## 故障排除

1. **连接超时**: 检查防火墙和网络配置
2. **认证失败**: 确认用户名和密码正确
3. **权限问题**: 确保数据库用户有足够权限

## 安全建议

1. 生产环境始终使用 SSL 连接
2. 使用强密码
3. 限制数据库用户权限
4. 定期更新 SSL 证书
5. 监控数据库连接日志
