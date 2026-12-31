# API

`api/_core/` 是一个 Axum 服务。`api/` 顶层只放 Vercel 函数入口 `index.rs`，`.rs` 源码全部收在 `_core/` 下（`_` 开头的目录 Vercel 不会当成函数）。它读取环境变量，可选连接 Postgres，然后在一个进程里提供下面这些 HTTP 接口。

没有 `DATABASE_URL` 时进程仍能启动，需要落库的接口会返回数据库未连接。媒体、模型和定时任务也都按对应环境变量是否配齐来决定能不能用。

## 运行

要求 Rust 2021 工具链。

```text
cd api/_core
cargo run
```

默认监听 `0.0.0.0:8080`。用 `ACG_API_ADDR` 修改地址，例如 `:8080`。示例变量在 `.env.example`。启动时会按顺序读取 `/opt/acg-api/.env`、`.env` 和 `../.env`（已有的环境变量不会被覆盖，和 Go 版行为一致）。示例文件在 `api/.env.example`，填好后放 `api/.env` 即可，`api/_core` 下运行时会从上一级找到它。

```text
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test
```

## Vercel

仓库根目录的 `Cargo.toml` 是 Vercel Rust 构建入口，`api/index.rs` 把这里相同的 `router` 通过 `VercelLayer` 交给 `vercel_runtime`。`vercel.json` 将 `/api/:path*` 重写到 `/api/index`，前端仍使用原来的 `/api/...` 地址。

本地常驻服务仍用上面的 `cargo run`，它继续监听端口并启动健康快照后台任务；Vercel 入口使用 Fluid compute 复用函数实例，不启动常驻定时任务。部署前在 Vercel 项目中配置同样的环境变量，然后运行 `vercel deploy`。

```text
cargo check --manifest-path ../../Cargo.toml --bin index
```

## 配置

| 变量 | 作用 |
| --- | --- |
| `DATABASE_URL` | PostgreSQL。后台按版本检查 `001_init.sql` 和 `002_read_indexes.sql`，大库先看下方上线顺序 |
| `ACG_IMPORT_REDIS_QUOTA` | 默认 `true`。从 Redis 迁往 PostgreSQL 时兼容旧计数；完成切换后设为 `false`，避免每天首次读取依赖 Redis |
| `ACG_QUOTA_RETENTION_DAYS` | 默认不清理历史配额。显式填写 30–3650 的整数天数才启用，超范围或无效值不清理 |
| `SESSION_SECRET` | 会话 cookie 签名 |
| `OWNER_EMAIL` | 站长账号 |
| `ACG_ALLOWED_ORIGINS` | 允许带 cookie 的跨域来源 |
| `DEEPSEEK_API_KEY` | 聊天模型。请求发到 `DEEPSEEK_BASE_URL/v1/chat/completions` |
| `AGNES_API_KEY`、`DASHSCOPE_API_KEY` | 生图。Agnes 优先，没有时用百炼。`ALIYUN_BAILIAN_API_KEY` 也可以代替百炼密钥 |
| `R2_ACCOUNT_ID`、`R2_ACCESS_KEY_ID`、`R2_SECRET_ACCESS_KEY`、`R2_BUCKET`、`R2_PUBLIC_BASE` | 图片对象存储 |
| `UPSTASH_REDIS_REST_URL`、`UPSTASH_REDIS_REST_TOKEN` | 共享缓存、分钟限流、热门榜；未配置 PostgreSQL 时也负责每日配额 |
| `ZILLIZ_URI`、`ZILLIZ_TOKEN`、`ZILLIZ_COLLECTION` | 站内内容检索（Zilliz Cloud，BM25 全文检索） |
| `QSTASH_CURRENT_SIGNING_KEY`、`QSTASH_NEXT_SIGNING_KEY` | 校验内部调度请求 |
| `GITHUB_TOKEN`、`GITHUB_REPO`、`OWNER_PUBLISH_GITHUB_BRANCH` | 站长把文章、友链、动态和图册写回仓库；也用于部署状态与「创造纪事」提交时间轴读取 |
| `SMTP_HOST`、`SMTP_PORT`、`SMTP_USER`、`SMTP_PASS`、`SMTP_FROM`、`MAIL_NOTIFY_TO` | 留言邮件 |
| `SYNC_TRIGGER_TOKEN` | 手动同步口令。留空时只接受站长会话 |
| `GUESTBOOK_MAIN_POSTS_ENABLED` | 主留言区是否接受新留言。友链分区不受影响 |
| `ACG_CONTENT_ROOT` | 建站索引时读取的内容目录 |
| `ACG_PUBLIC_ORIGIN` | 调度签名里核对的公开地址 |
| `OSM_TILE_HOST` | 可选。OpenStreetMap 瓦片源，默认 `https://tile.openstreetmap.org`，无需密钥。瓦片代理 `/api/client/map-tile` 按 `{z}/{x}/{y}.png` 拉取 |

## 接口

请求体上限 8MB。跨域在配置了来源时允许携带 cookie。

### 状态与访客

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/v1/health` | 数据库、Redis、向量库和对象存储的探测结果 |
| GET | `/api/server/info` | 主机名以外的运行信息：系统、内存、CPU、启动时长 |
| GET | `/api/client/network` | 访客地区和掩码后的 IP |
| GET | `/api/client/place` | 访客 IP 定位的坐标和城市，给菜单圆框地图用 |
| GET | `/api/client/map-tile/{layer}/{z}/{x}/{y}` | OpenStreetMap 瓦片代理。图层限 `osm`，z 1~19，无需密钥 |
| GET | `/api/client/repo-commits` | 「创造纪事」提交时间轴。读配置仓库分支最近 30 条提交说明，进程内 + Redis 双层缓存 10 分钟，失败 30 秒负缓存；未配置返回 `configured=false`，不可达返回 `available=false` |

### 账号

Cookie 名是 `acg_session`，HttpOnly，SameSite=Lax。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/auth/me` | 当前登录状态 |
| POST | `/api/auth/register` | 注册 |
| POST | `/api/auth/login` | 登录。站长在配置了安全答案时先返回校验题 |
| POST | `/api/auth/verify-security` | 提交安全答案后再发会话 |
| POST | `/api/auth/logout` | 退出 |
| PATCH | `/api/auth/profile` | 修改资料 |
| POST | `/api/auth/avatar` | 上传头像 |

### 留言

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/guestbook/messages` | 分页列表。站长能看到隐藏留言和掩码 IP |
| POST | `/api/guestbook/messages` | 发表或回复。分区为 `guestbook` 或 `friends` |
| PATCH | `/api/guestbook/messages/{id}` | 站长修改状态 |
| DELETE | `/api/guestbook/messages/{id}` | 站长删除 |

游客每天 10 条、每小时 3 条；登录用户每天 30 条、每小时 10 条。60 秒内相同正文会被拒绝。

### 内容

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/content` | 最近 30 条，`?view=summary` 返回最多 42 字的摘要 |
| GET | `/api/content/{kind}` | 默认兼容完整内容。加 `?view=summary` 返回 `excerpt` 而非 `body`，文章最多 120 字，建站日志最多 80 字且有全文非空白字符数 `words` |
| GET | `/api/content/{kind}/{id}` | 按栏目和数字 ID 获取单条完整 `item`，栏目不符或不存在返回 404 |
| GET | `/api/v1/bangumi/list` | 番剧列表 |
| GET | `/api/v1/radar/feed` | UP 主动态 |
| GET | `/api/v1/bili/videos` | 投稿列表。封面走 `/api/v1/acg/image/{name}` |
| GET | `/api/v1/wallpapers/draw` | 抽一张壁纸。`source=api` 时只抽接口壁纸 |
| GET | `/api/v1/search` | Zilliz BM25 检索。未配置时返回空列表 |

`POST /api/v1/sync/trigger` 由部署口令或站长会话触发，立即返回。同一时间只跑一次，内容是投稿、番剧和雷达。

### 聊天与生图

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET、POST | `/api/chat` | 查询额度或发送一句问题。回复字段是 `reply` |
| GET | `/api/chat/stats` | 按天和当天小时汇总 |
| GET、POST | `/api/ai/image` | 生图额度或生成一张图 |
| GET | `/api/ai/image/gallery` | 按时间、ID 倒序。把 `nextCursor` 原样 URL 编码后传作 `before`，为 null 时已到底。仍接受旧时间游标，但旧游标不能区分同一时刻的记录 |

聊天额度：游客每天 10 次，登录用户每天 50 次，两次请求至少间隔 5 秒。站长不占每日次数，仍受这 5 秒限制。另外还有每分钟次数限制：聊天 20 次，生图 6 次，图库 60 次。

聊天请求可以带上 `pageUrl`、`pageTitle` 和 `pageContext`。这些字段会放进发给模型的用户消息，固定答案仍按问题原文匹配。

### 站长

这些接口都要站长会话。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/owner/status` | 用户数、草稿、固定答案和未读提醒 |
| GET | `/api/owner/emails` | 注册用户和留言联系邮箱 |
| GET、POST | `/api/owner/drafts` | 草稿列表和新建 |
| POST | `/api/owner/publish` | 把文章写到 GitHub |
| POST | `/api/owner/friends` | 友链，写到新分支并开拉取请求 |
| POST | `/api/owner/moments` | 动态 |
| POST | `/api/owner/gallery/images` | 图册 |
| POST | `/api/owner/ai/fixed-answers` | 固定答案 |
| PATCH | `/api/owner/notifications/{id}/read` | 提醒标为已读 |
| POST | `/api/owner/uploads` | 上传图片 |
| POST | `/api/owner/uploads/presign` | 预签名上传地址 |
| POST | `/api/owner/assets` | 按文章或相册保存图片 |

### 内部任务

`/api/internal/` 下的接口在配置了 QStash 签名密钥时校验 `Upstash-Signature`。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| POST | `/api/internal/sync/bili` | 同步投稿和番剧，等待结果 |
| POST | `/api/internal/sync/radar` | 同步雷达 |
| POST | `/api/internal/sync/wallpaper` | 从壁纸接口补图 |
| POST | `/api/internal/maintenance` | 过期会话、安全问答、120 天前的小时统计，以及可选的历史配额。每次每表最多 1000 条，跳过已锁行，积压需重复调度；不清理日统计与审计日志 |
| POST | `/api/internal/index-content` | 只重建 Markdown 文件索引，不影响数据库文章或图片 |
| POST | `/api/internal/reindex` | 站长会话或签名任务。`{"entryId":123}` 按库中现状同步单条文章或日志（已删除则移除其分片）；空请求体或 `{}` 才做全量重建 |
| POST | `/api/internal/jobs/image/{id}` | 补存一张已经生成的图片 |

## 数据库上线与回归

1. **索引先行。** 小库可在启动任务中迁移。已有大库先确认 001 表结构，在发布新版前用直连维护会话把 `_core/migrations/002_read_indexes.sql` 中每个 `CREATE INDEX IF NOT EXISTS` 改为 `CREATE INDEX CONCURRENTLY IF NOT EXISTS` **逐条、在事务外**执行，不修改仓库脚本。核对 `pg_get_indexdef` 和 `pg_index.indisvalid`；同名但失效或定义不同的索引不会被 `IF NOT EXISTS` 修复，需先由维护人员处理。应用用事务级 advisory lock 复查版本，成功后才记录指纹。首次启用空库时等待后台迁移成功再接流量。
2. **切换配额。** 不让 Redis 旧实例与 PostgreSQL 新实例同时接写，先排空在途请求。每日配额按北京时间换日；已有同身份同日的 PG 行优先，缺行才按配置读 Redis，在第一次成功预占时带入旧值。两边已有计数不会相加，切换前需核对差异。全部实例切换并跨过北京时间零点后设 `ACG_IMPORT_REDIS_QUOTA=false`；新建 PG 库且没有旧计数时可一开始就关闭。退款使用原后端和原日期，不跨后端补扣。聊天固定答案不消耗模型配额。统计按 UTC 小时桶还原北京时间的 1–90 天，日表仍作 UTC 归档；缺少小时记录的旧日统计不能准确拆分，不用配额估算成功次数。
3. **先部署 API 再更新前端。** 摘要和全文列表缓存分开，写入和删除时共同失效，TTL 30 秒；详情不缓存。发布、删除文章和日志只投递单条索引任务。未配置 QStash 时，进程内异步任务仅尽力执行。历史数据库文章可用站长全量任务补建，按 ID 每批读取 32 条正文、100 张图，向量请求每批最多 100 个分片。全量任务按命名空间先删再写，不是原子切换；低峰执行，失败时复查配置（包括 Markdown 目录）并重试。

从仓库根目录运行。**只用一次性本机 PostgreSQL**，创建专用用户 `rustblog_test` 和同名用户拥有的库 `rustblog_sql_test`，测试端口示例为 55921。回归在独立 schema 内执行；向量服务用本机 HTTP 模拟，不需要外部凭据。基准在事务内创建 10 万张图片、10 万条留言和 1000 名用户，最终回滚。不要将这些命令指向业务库。

```powershell
$env:RUSTBLOG_TEST_PORT = '55921'
cargo test --offline --locked --manifest-path api/_core/Cargo.toml --lib isolated_postgres_regressions -- --ignored --nocapture
psql -X -h 127.0.0.1 -p 55921 -U rustblog_test -d rustblog_sql_test -v details=1 -f api/_core/tests/sql_read_plans.sql
```

对比同一数据和查询建索引前后的 `EXPLAIN (ANALYZE, BUFFERS, TIMING OFF)`，预热一次、再测五次取中位数。`thread page` 为实际取树语句，`thread count` 是单独的根留言计数，`thread rejoin` 和 `thread inline` 用于对照不同回表方式。结果不含网络、序列化和连接池等待。上线后经授权再按相同工作负载对照 `pg_stat_statements` 的调用次数、总耗时、每次读取块数及 API 的 P95 延迟；不要据本机造数推断线上倍率。
