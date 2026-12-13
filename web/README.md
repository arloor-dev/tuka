# Tuka Web (`web/`)

Tuka Monorepo 的 Web 端（原 `stock-vite`）：React Router 7 页面 + 同源 `/api/agent/*` BFF（支持直连多端 `tukad` 目标以及兼容旧 Agent 代理）。目录、路由和排障见 [AGENTS.md](AGENTS.md)。

`/agent` 连接选中的 Tuka 目标；当前 `tukad` 会话支持导出 Markdown，只有目标声明 `features.share` 才显示分享按钮。`/settings` 管理连接目标、默认模型、飞书绑定状态、长期记忆与定时任务，不提供技能上传。`/share/:token` 和旧技能接口保留用于兼容。

MySQL 若要求 SSL，用 `.env` 里的 `DB_SSL_MODE`，说明见 [MYSQL_SSL_CONFIG.md](MYSQL_SSL_CONFIG.md)。

## 本地开发

需要 Node.js 26+。

```bash
cd web
npm install
npm run dev
```

打开 `http://127.0.0.1:5173/agent`。

```bash
npm run typecheck
npm run build
```

生产部署走本目录 `deploy.sh`（镜像 `docker.io/arloor/app:tuka-web`，更新远端 Docker Compose 的 `web` 服务）。

## 生成密码 bcrypt hash

```bash
npm run gen-password <your_password>
```
