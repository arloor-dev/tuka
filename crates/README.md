# Tuka Rust Runtime

[路线图和实际覆盖](tuka-harness/docs/RUNTIME-ROADMAP.md) · [实施决定](tuka-harness/docs/DECISIONS.md)

## Desktop 和无头服务

从仓库根目录运行 `python3 scripts/build-tukad.py build --debug`，或在本目录运行 `cargo build --locked -p tukad-rs`。包名为 `tukad-rs`，产物为 `tukad`。Desktop 启动同目录二进制，使用 stdin 传递 Bearer 和数据库密钥，关闭 stdin 退出。独立部署用 `tukad --headless --data-dir /path/to/isolated-profile --workspace-dir /path/to/work --addr 127.0.0.1:18789`。使用独立配置和凭据，避免接触在用档案。无头和桌面服务使用相同会话、模型和工具代码。详细步骤见[开发指南](../docs/local-development.md)与[打包和数据库](../docs/database-encryption.md)。

产品无头服务可用 `tukad relay status` 查看指纹，按[无头接入指南](../docs/deployment.md#headless-relay)启用 Relay V3，再用 `tukad pair` 配对。命令需要同一服务用户、同一数据目录与本机回环网络，不使用 `TUKA_DAEMON_URL`。独立的 `--profile/--state-dir` 开发入口不提供此管理面。

## 编码命令行

从这个目录执行 `cargo build --locked -p tuka-agent --bin tuka-code`。可执行文件位于 `target/debug/tuka-code`。`tuka-harness` 是独立的纯内核库，继续保留自己的锁文件。这个工作区无需准备 Go、ADK 或现有 tukad。

用 `target/debug/tuka-code --list-models --profile responses --base-url http://127.0.0.1:8123/v1` 可单独查询模型列表，无需工作区或会话库。Developer 和 Vertex 传入不含版本路径的源，Vertex 使用项目时通过 `--project`、`--location` 指定生成范围。此时令牌须为访问令牌。未指定项目时传 API Key。

Vertex 项目模式也可显式设置 `TUKA_VERTEX_SERVICE_ACCOUNT_JSON`，内容为服务账号 JSON，使用 Google Vertex 官方域名。额外连接、子代理沿用各自的环境变量前缀。此方式与同一连接的令牌和 OAuth 槽互斥。私钥只从进程环境读取，避免写入命令行、日志或仓库。

## 单次编码

凭据从进程环境变量 `TUKA_MODEL_TOKEN` 注入，命令行不接收密钥。只信任自己选定的模型服务。工作区中读取的文件、根规则和工具结果会作为模型上下文发送。默认允许读取绑定目录，未授予修改或命令权限。此例用本机模拟服务，服务需自行提供。

```sh
target/debug/tuka-code --workspace /path/to/project \
  --profile responses --base-url http://127.0.0.1:8123/v1 --model local \
  --task '检查项目的测试入口'
```

- `--allow-write` 授予文件工具写入权限。`--allow-command 'cargo check'` 只允许在首个工作区运行这一条命令。重复参数可增加授权。构建和测试会执行项目里的任意代码，工作目录和命令匹配均不提供系统级沙箱。
- `--verify 'cargo check'` 要求最后一次对应命令回执成功且晚于最后一次文件写入，需要同时授权。`file_checks` 核对本轮文件工具实际写入和删除的路径，不能证明命令内部的全部副作用。
- `--scope-path src/lib.rs --review-task '检查这次变更的错误处理'` 开启独立只读复核。可重复指定文件名，最多 64 个 UTF-8 文本文件，变更前后各合计不超过 1 MiB。复核以初始工作树为基准，保留本来已有的修改。新会话收到你指定的问题、文件列表、内容版本和差异，不继承写入者的对话。普通任务的 Scope 用于说明范围，工具授权根目录仍由 `--workspace` 决定。
- `inspection.complete` 只表示复核已返回且范围与文件版本能核对，不代表模型认可修改。可按 `inspection.files[].current` 找到复核期间变化的文件。范围外文件工具写入、无法归因的差异或过期均返回部分完成。
- `--profile oauth` 使用既有 Coding 工具表中的 `apply_patch` 扩展。`--home` 显式选择用户规则和技能搜索目录。`--progress` 向标准错误输出进度。
- 标准输出为 JSON。退出码 0 表示已完成，1 表示部分完成或任务错误，2 表示参数、配置或运行入口错误。

模块回归用 `cargo test --locked -p tuka-agent --test coding` 等目标，按涉及的模块选取。测试用隔离临时目录和模拟模型。不要用本机在用的用户库或凭据运行夹具。
## 跨进程恢复

`tuka-code --state-dir /private/path --session demo` 将工作区快照、验证契约、模型输出和工具回执写入专用状态目录。带上原连接和工作区参数，使用 `--resume` 从最后一个安全的模型步骤继续。权限每次重新授予。`--compact-keep N` 在新任务前压缩已完成的历史，保留最后 N 轮。未拿到工具回执的轮次必须核对实际结果，不能当成未执行重做。

通过 `--max-input-tokens` 设定本地输入预算，`--trigger-ratio` 默认为 0.95。两个入口共用前台压缩。预算基于出线请求估算，实际消耗以模型返回为准。`tuka-code --compact-keep N` 可在新任务前保留 N 个完整轮次并压缩更早历史。

状态目录必须位于项目以外。普通 SQLite 与 SQLCipher 不能混用。设置独立的 `TUKA_RUNTIME_KEY`（32 字节随机值的 64 位十六进制表示）可创建或打开加密目录。不要指向桌面数据目录或复制真实用户数据。当前进程持有独占写锁。

## 指定模型的隔离开发入口

从 `crates/` 构建 `cargo build --locked -p tukad-rs`。下例显式选择本地模型，以新建的隔离目录运行。`TUKA_DAEMON_TOKEN` 从宿主注入，至少 32 个可见 ASCII 字符。首次启动打印一行 ready JSON，包含实际回环地址、实例 ID 和本次启动 ID。客户端通过 `Authorization: Bearer` 鉴权。

```sh
target/debug/tukad --addr 127.0.0.1:0 \
  --workspace /path/to/project --state-dir /path/to/new-private-runtime \
  --profile responses --base-url http://127.0.0.1:8123/v1 --model local
```

- 可用 `--desktop-client /absolute/path/to/tuka` 启动已构建的受信开发客户端，二进制需在工作区和状态目录之外。此时由 Rust 创建临时访问令牌，无需提供 `TUKA_DAEMON_TOKEN`。通过现有外部连接模式传递地址和令牌，客户端使用状态目录旁的同名 `-client` 目录。只接受首次创建或带相同实例标识的目录。客户端退出后关闭宿主，不接管桌面自动重启、系统钥匙串或安装路径。
- `--token-stdin`、`--db-key-stdin` 与 `--watch-stdin` 支持令牌、v1 密钥信封、EOF 退出。开发入口与 Desktop 默认入口使用同一进程协议。
- `--allow-coding` 允许显式 `/coding` 发起子任务。子任务继承文件写入和精确命令授权，无递归授权。Plan 限制沿用原静态规则和用户消息。`--allow-memory-write` 单独允许写入此状态库的用户记忆。
- `--images` 启用图片工具和图片附件，`--files` 启用文件附件。`POST /api/chat/media` 接受 multipart 上传，`GET /api/chat/media/{id}` 下载原件。每次提交合计最多四个附件、50 MiB，单图不超过 10 MiB，图片合计不超过 20 MiB。`--allow-origin https://example.org` 指定可由网页或图片工具访问的公共源，跨源跳转也要授权。`--search-base-url` 使用单独的 `TUKA_SEARCH_TOKEN` 调用 DeepSeek 搜索。模型原生托管工具由选定的 Provider 配置决定，独立于本机抓取授权。
- `GET /api/chat/capabilities` 查询可用功能。`POST /api/chat/submissions` 支持 operationId、毫秒 issuedAt、historyEpoch 和 message。`GET /api/chat/sessions/{sessionId}/run-state` 返回 active、queue、bootId 和 revision。`GET /api/chat/sessions/{sessionId}/run-stream?bootId=…&runId=…&cursor=0` 通过 SSE 交付事件。收到 reset 后重新加载会话详情。`POST /api/chat/run_sse` 支持空闲会话直接流式运行。
- 空闲会话可用 `POST /api/chat/sessions/{sessionId}/compact` 提交包含 `operationId`、`historyEpoch` 和 `issuedAt` 的操作。收到 `202` 后用返回的运行 ID 订阅 SSE。相同操作 ID 重试不会再次生成摘要。
- 运行 `cargo test --locked -p tukad-rs --test http` 可在本地自动启动临时进程和模拟模型，验证鉴权、真实文件工具、队列、SSE 和加密重启。测试无需外部凭据。
## 授权与后台任务

- 在本机主代理会话提交时指定 `"asyncTasksV1":true`，并在宿主启动时用 `--allow-command` 指定命令原文。模型才能用 `shell` 的 `background` 参数启动后台任务。Plan 下不允许发起或取消后台任务。用 `await_task`、`cancel_task` 管理，命令与 Coding 子代理可并行执行。每条命令保留 stdout 与 stderr 各最后 64 KiB。`Read` 可以使用回执中的 `tuka-task://` 路径。`GET /api/chat/sessions/{sessionId}/async-tasks/{taskId}/output` 支持 `stream`、`cursor` 或 `before`、`limit` 和 `alignLine`，后缀 `/raw` 支持 `stripAnsi` 和 `maxBytes`。
- `mcp_search` 和 `mcp_call` 在主代理工具表中保持固定。启用时给 `tukad` 同时提供 `--token-stdin --watch-stdin --mcp-config FILE --mcp-sha256 DIGEST`。FILE 是工作区外单独审核的 JSON 文件，DIGEST 是其 SHA-256 小写十六进制。只启用 `mcpServers` 中标为 `enabled: true` 的连接。stdio 使用绝对 `command` 和 `cwd`。HTTP 使用固定 HTTPS 地址，本机模拟端允许回环 HTTP。`headers` 和 `env` 中的环境变量引用限于 `${env:TUKA_MCP_EXAMPLE}`，不要在配置中写入明文凭据。每个已启用的工具均应视为授权本机程序或远程系统执行相应操作，可用 `disabledTools` 移除特定工具的执行资格。
- 两个进程默认从 `TUKA_MODEL_TOKEN` 读取一次性访问令牌或 API Key。可选 `--oauth-slot NAME` 仅支持 OpenAI OAuth 官方 API 或指定项目的 Vertex 官方端点，必须使用新建的加密状态目录。第一次使用该名称时从环境读取 `TUKA_OAUTH_CLIENT_ID`、`TUKA_OAUTH_REFRESH_TOKEN`，Google 客户端按需读取 `TUKA_OAUTH_CLIENT_SECRET`。使用专门授权的测试账户，不能复制在用客户端的刷新令牌，交换操作可能使旧令牌失效。后续只从加密库加载此名称的授权。若交换中断且无法确认新令牌是否已签发，需要重新授权并选择新名称。此功能不接管登录、撤销或账号选择界面。
开启异步任务的会话在下一次模型请求中接收未领取的后台结果。只在模型响应成功写入会话时确认，空闲期间仅通知客户端。旁聊会继承已投递的对话内容，不能领取父任务。

运行中前台命令的 `shell_task_output_available` 通知只带身份、状态与字节计数。`GET /api/chat/sessions/{sid}/shell-output?invocationId=…&callId=…&stream=stdout` 支持同一套分页参数，每路保留最新 64 KiB，完成即释放。命中后台任务时返回 `promoted: true`。

## 核对中断的工具调用

- `tuka-code --workspace DIR --state-dir STATE --session ID --review` 离线读取状态，不需要模型参数或模型凭据。若返回 `needs_review`，按 `calls` 顺序核对每项外部效果。将返回的原始 `cursor` 以及 `receipts` 数组作为一个 JSON 对象，传给相同参数下的 `--reconcile-stdin`（代替 `--review`）。每项需要 `callId`、`name` 和非空对象 `result`。不要在无法确认时假定调用成功。核对只写入回执。状态进入 `resumable` 后，显式指定原模型、授权参数和 `--resume` 即可续调。
- 独立守护进程用 `GET /api/chat/sessions/{sid}/recovery` 读取状态。仅受管进程允许 `POST /api/chat/sessions/{sid}/review`，请求内容同上并附 `historyEpoch`。若返回 `waiting_for_user`，按问答流程回答。若为 `resumable`，可用 `POST /api/chat/sessions/{sid}/resume` 提交 `operationId`、毫秒 `issuedAt`、`historyEpoch`、`expectedRevision`（取返回的 `revision`）和 `cursor`。应保留操作 ID 重试。续调复用原运行和模型调用额度。重启后 SSE 使用本次启动 ID。
## 父子模型连接

主代理可用 `--thinking` 指定固定推理档位。未配置子路由时，Coding 与主代理使用同一连接，各自保留独立会话和缓存身份。需要使用第二个模型时，同时传入 `--allow-coding` 和 `--coding-route`，例如

```sh
--coding-route '{"provider":"worker","profile":"chat","model":"code","thinkingLevel":"high","baseUrl":"http://127.0.0.1:8124/v1","maxInputTokens":64000}'
```

`provider` 是与主连接不同的本机连接名。可选字段还包括 `project`、`location` 和 `oauthSlot`。第二连接只使用 `TUKA_CODING_MODEL_TOKEN`，或独立凭据槽与 `TUKA_CODING_OAUTH_*`。连接绑定在独立状态目录，改用另一端点需另建目录。客户端用 `GET /api/chat/models` 查看生效配置。`/coding` 仍需显式请求。

后台 Coding 的界面通过 `subagent_task_updated` 收进度和终态，通过 `GET /api/chat/sessions/{sid}/async-tasks?subagentIds=ID1,ID2` 按 ID 补取。按 `taskId` 和 `revision` 合并，单次最多 32 个 UUID。同步和后台 Coding 均可通过 `GET /api/chat/sessions/{sid}/subagent-sessions/{id}` 查看所属子会话。
其他子代理可使用 `--browser-route` 和 `--computer-route`，凭据前缀分别为 `TUKA_BROWSER_` 和 `TUKA_COMPUTER_`。子代理图像工具须在该连接声明 `"images":true`，回传截图还需主连接具备图像能力。角色模型配置不授予控制权限。

为新会话增加可选主模型时，可重复指定以下参数。额外连接的图片和文件能力默认关闭，可显式设置 `images` 和 `files`。Gemini 可另设 `geminiSearch` 和 `geminiCode`。

```sh
--model-route '{"provider":"team-chat","profile":"chat","model":"local","baseUrl":"http://127.0.0.1:8125/v1"}'
```

新会话用 `"model":"team-chat"` 选择。令牌只从 `TUKA_ROUTE_TEAM_CHAT_MODEL_TOKEN` 获取，刷新凭据使用同前缀的 `OAUTH_*`。别名限英文、数字、短横线和下划线，转换后相同的凭据前缀与重复的 OAuth 槽位均会被拒绝。连接集固定在独立目录内。续聊可省略连接名，不能将已有会话指向另一条连接。

同一连接可重复传入 `--model-option '{"provider":"team-chat","id":"local-large","thinkingLevel":"high"}'`，可选 `maxInputTokens`。新会话提交 `"model":"team-chat","chatModel":{"id":"local-large","thinkingLevel":"high"}`。目录接口 `GET /api/chat/model-catalog?provider=team-chat` 和无凭据的 `POST /api/chat/settings/models` 仅显示预置项。会话内不能更换。需要用现有加密槽查询完整上游目录时，在独立命令 `tuka-code --list-models` 中同时提供 `--state-dir`、`--oauth-slot` 和 `TUKA_RUNTIME_KEY`。

## 会话与工作台

- 受管模式用 `GET/POST /api/chat/projects` 列表或创建，`PUT/DELETE /api/chat/projects/{id}` 更新或删除。项目仅接受 `--workspace` 内的绝对目录。新会话提交 `projectId` 后绑定当时的根目录列表，之后项目变动不影响该会话。命令仍按获准的原始工作目录执行。列表 `?projectId=` 仅选无项目会话，省略参数取全部。
- `GET /api/chat/workspace` 显示当前规则和技能元数据，附加 `sessionId` 或 `projectId` 选择来源。子路径 `/files?q=…&markdownOnly=1` 搜索文件，`/file?path=…` 读取 50 MiB 以内普通文件，`/directories` 仅供受管目录选择。文件和媒体预览可加 `w=320`、`640` 或 `1024`，按响应头 `X-Image-Variant` 区分缩略图与原件，`download=1` 总是取原件。
- `GET /api/chat/sessions` 支持分页，`PATCH /api/chat/sessions/{sid}` 修改标题，子路径 `/navigation` 更新置顶、已读和归档状态，`GET /api/chat/sessions/{sid}/export` 获取 Markdown。`POST /api/chat/sessions/{sid}/rollback` 的 `eventId` 必须指向用户消息，回滚会移除这条消息及之后的历史。`DELETE /api/chat/sessions/{sid}` 删除会话。前者在请求体、后者在查询参数中提供 `operationId`、`issuedAt`、`historyEpoch`、`expectedRevision` 以便安全重试。两种操作都不撤销文件修改和外部效果。
- `POST /api/chat/sessions/{sid}/side-chats` 创建旁聊，可带 `title`、`operationId`、`issuedAt` 和 `historyEpoch`。同路径 GET 列出旁聊。会话详情默认只显示分叉后的事件，`?includeInherited=1` 可读继承历史。旁聊不能再分叉或回滚到继承区间。删除主会话会同时删除其旁聊，任何一条仍在忙时整组保留。
- `GET /api/chat/memories` 列出当前用户的记忆，`/memories/search?q=…` 搜索，`/memories/files/{path}` 读取。启用 `--allow-memory-write` 后允许按 `expectedRevision` 更新或删除。
- `GET /api/chat/sessions/{sid}/work` 返回方案和任务。受管运行时可加 `--token-stdin --watch-stdin --artifacts-dir DIR`，在状态和工作区目录外另存明文方案。`POST /api/chat/sessions/{sid}/artifacts/restore` 从已验证的会话快照生成新副本。即使启用了 SQLCipher，导出的文件也是明文。
- 显式传入 `--git-executable /usr/bin/git` 可启用 `GET /api/chat/workspace/git` 与 `/workspace/diff?repo=绝对根目录&path=相对文件名`。可按 `projectId` 或 `sessionId` 限定。独立宿主只处理授权根上的普通仓库，最多显示 200 个文件，每份差异限制 128 KiB。使用受信的本机 Git，不授予模型命令权限。

## 离线会话副本

先关闭使用这份独立状态目录的进程。使用同一 `TUKA_RUNTIME_KEY` 读取和输出，未设置时为明文。用 `--kind coding` 选择独立 Coding 会话，主代理省略该参数。`--backend` 应是目标兼容连接实际使用的续接标识，不能只凭模型名猜测。示例使用 OpenAI。

```sh
cargo run --locked -p tuka-agent --bin tuka-session -- --kind coding --session demo \
  export --state-dir /private/state --backend openai --output /private/copies/demo.db
cargo run --locked -p tuka-agent --bin tuka-session -- --kind coding --session demo \
  inspect --archive /private/copies/demo.db
```

导出只接受已结束、无未决工具的原生会话，目标须在工作区和状态目录之外。只写新文件，不修改源库。`inspect` 仅输出计数和扩展状态。附加 `--connection local --model 模型名 --backend openai` 可核对旧事件的续接投影，Gemini 原生部件再加 `--signed-parts`。该操作不会调用模型或工具。对于普通兼容副本可用 `--app`、`--user`、`--agent` 指定归属。文件含对话、私有模型续接和工具输入输出，可能包含敏感信息。外部媒体只含引用。凭据库、文件、队列、笔记、子任务、导航和工作区快照均未归档，不能用作安装目录备份。
`tukad --idle-compaction-minutes 20` 可选启用空闲摘要。`--idle-compaction-min-tokens` 默认 85000，受模型输入阈值约束。需要可估计的输入上限，自定义连接可用 `--max-input-tokens` 指定。该功能会发起真实模型请求并产生费用，单独启动宿主时默认关闭。只有在新内容足够多、压缩确实节省输入且无其他活动时才写入摘要。
## 可选控制程序

`tukad` 仅在受管模式下接受 `--token-stdin --watch-stdin --controllers FILE --controllers-sha256 DIGEST`。`DIGEST` 是审核过的 JSON 原始字节的 SHA-256 小写十六进制。配置和程序都必须位于工作区及状态目录外。每个程序使用规范绝对路径，`sha256` 固定其文件内容。下面是结构示例，保留需要的设备即可。

```json
{
  "browser": {
    "binary": "/private/controllers/agent-browser",
    "sha256": "<binary sha256>",
    "browser": "edge", "profile": "Default", "session": "isolated",
    "cdpPort": 9222,
    "calls": [["snapshot", "-i"], ["screenshot"]]
  },
  "computer": {
    "binary": "/private/controllers/mac-ctl",
    "sha256": "<binary sha256>",
    "calls": [["windows", "--app", "Example"]]
  }
}
```

宿主只接受已经授权并固定的浏览器会话。确认端口和档案归属后再启用，程序不得依赖另一个 Go 服务。`calls` 按完整参数数组授权，每项都可能被多次调用。模型无法自选可执行文件、连接或输出目录。图像工具还需 `--images`，截图与裁剪只在子任务内临时保留。**即使只读，屏幕和控制程序输出也可能包含敏感信息并发送给模型。** 不要把密码、令牌或敏感输入放进授权清单。切换控制程序配置需独立状态目录。

用 `--builtin-skills-dir DIR` 指定随包目录，可重复使用 `--require-skill NAME` 声明必需项。设备关闭时自动过滤对应的内置 `agent-browser` 或 `computer-use`，用户及项目自有技能不会因此获得设备权限。
共享 Skill 可用重复的 `--skill-link-root DIR` 声明专用目录，授权范围仅限发现到的技能目录链接和该技能的相对资源。不要授权整个主目录。切换链接目标后旧快照拒绝加载，压缩后按新快照重新发现。

Gemini 的搜索和代码执行分别由 `--gemini-search` 和 `--gemini-code` 开启，使用前确认所选模型支持组合工具。
