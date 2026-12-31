//! Opt-in regression suite. Only accepts a loopback port, never an application URL.
use super::*;
use crate::quota::{Bucket, Claim, Kind};
use http_body_util::BodyExt;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};

async fn json_ok(response: Response) -> Value {
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL instance (see API README)"]
async fn isolated_postgres_regressions() {
    let port: u16 = std::env::var("RUSTBLOG_TEST_PORT")
        .unwrap()
        .parse()
        .unwrap();
    assert!(port >= 1024 && !matches!(port, 5432 | 6543));
    let schema = format!("regression_{}", Utc::now().timestamp_micros());
    let opts = PgConnectOptions::new()
        .host("127.0.0.1")
        .port(port)
        .username("rustblog_test")
        .database("rustblog_sql_test")
        .ssl_mode(PgSslMode::Disable)
        .statement_cache_capacity(0)
        .options([("search_path", schema.as_str())]);
    let pool = PgPoolOptions::new()
        .max_connections(3)
        .connect_with(opts)
        .await
        .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&pool)
        .await
        .unwrap();
    let (a, b) = tokio::join!(crate::db::migrate(&pool), crate::db::migrate(&pool));
    a.unwrap();
    b.unwrap();
    crate::db::migrate(&pool).await.unwrap();
    let state = AppState::new(
        crate::Config::for_test(),
        Some(pool.clone()),
        reqwest::Client::new(),
    );
    check_gallery(&state, &pool).await;
    check_quotas(&state, &pool).await;
    check_messages(&pool).await;
    check_content(&state, &pool).await;
    crate::bili::check_snapshot(&pool).await;
    crate::feed::check_snapshot(&pool).await;
    crate::wallpaper::check_snapshot(&pool).await;
    check_maintenance(&state, &pool).await;
    check_index(&state, &pool).await;
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
}

async fn check_gallery(state: &AppState, pool: &sqlx::PgPool) {
    sqlx::query(
        "INSERT INTO ai_images (prompt, image_url, created_at)
        SELECT n::text, 'img', '2026-12-01 12:12:12.123456+00'::timestamptz
            + (n / 4) * interval '1 microsecond' FROM generate_series(1,62) n",
    )
    .execute(pool)
    .await
    .unwrap();
    let mut before = None;
    let mut prompts = Vec::new();
    for _ in 0..3 {
        let page = json_ok(
            image_gallery(
                State(state.clone()),
                HeaderMap::new(),
                Query(GalleryQuery {
                    limit: Some("60".into()),
                    before,
                }),
            )
            .await,
        )
        .await;
        for item in page["items"].as_array().unwrap() {
            prompts.push(item["prompt"].as_str().unwrap().parse::<i32>().unwrap());
        }
        before = page["nextCursor"].as_str().map(str::to_owned);
        if before.is_none() {
            break;
        }
    }
    assert_eq!(prompts, (1..=62).rev().collect::<Vec<_>>());
}

async fn check_quotas(state: &AppState, pool: &sqlx::PgPool) {
    for kind in [Kind::Chat, Kind::Image] {
        let bucket = || Bucket::new(kind, "user:4".into());
        let (a, b, c) = tokio::join!(
            bucket().claim(state, 3, 0),
            bucket().claim(state, 3, 0),
            bucket().claim(state, 3, 0)
        );
        let mut granted = Vec::new();
        for r in [a, b, c] {
            match r.unwrap() {
                Claim::Granted(held) => granted.push(held),
                Claim::Denied { used, too_fast } => assert!(too_fast && used == 1),
            }
        }
        assert_eq!(granted.len(), 1);
        let held = granted.pop().unwrap();
        assert_eq!(held.used, 1);
        held.refund(state).await;
        assert_eq!(bucket().used(state).await.unwrap(), 0);
    }
    sqlx::query("UPDATE ai_chat_quota SET used = 3, last_request_at = NULL")
        .execute(pool)
        .await
        .unwrap();
    let bucket = || Bucket::new(Kind::Chat, "user:4".into());
    assert!(matches!(
        bucket().claim(state, 3, 0).await.unwrap(),
        Claim::Denied {
            used: 3,
            too_fast: false
        }
    ));
    assert!(
        matches!(bucket().claim(state,-1,0).await.unwrap(), Claim::Granted(held) if held.used == 4)
    );
    record_chat(state, &None, ChatStat::Success).await.unwrap();
    record_chat(state, &None, ChatStat::NotConfigured)
        .await
        .unwrap();
    for table in ["ai_chat_daily", "ai_chat_hourly"] {
        let counts = sqlx::query_as::<_, (i64, i64)>(sqlx::AssertSqlSafe(format!(
            "SELECT SUM(success), SUM(not_configured) FROM {table}"
        )))
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(counts, (1, 1));
    }
    let body = json_ok(
        chat_stats(
            State(state.clone()),
            Query(DaysQuery {
                days: Some("2".into()),
            }),
        )
        .await,
    )
    .await;
    assert_eq!(body["summary"]["periodSuccess"], 1);
    assert_eq!(fixed_answer(state, "").await.unwrap(), (false, None));
    sqlx::query(
        "INSERT INTO ai_fixed_answers(question,normalized_question,answer)
        VALUES ('hello','hello','world')",
    )
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(fixed_answer(state, "").await.unwrap(), (true, None));
    assert_eq!(fixed_answer(state, "other").await.unwrap(), (true, None));
    assert_eq!(
        fixed_answer(state, " HELLO ").await.unwrap(),
        (true, Some((1, "world".to_string())))
    );
    let body = serde_json::from_value(json!({"message":"HELLO"})).unwrap();
    let answer =
        json_ok(chat_post(State(state.clone()), HeaderMap::new(), AppJson(body)).await).await;
    assert_eq!(answer["reply"], "world");
    assert_eq!(answer["used"], 0);
    assert_eq!(answer["fixedAnswersEnabled"], true);
    let guest_rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM ai_chat_quota WHERE identity_key <> 'user:4'")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(guest_rows, 0);
    let mut retired = state.clone();
    retired.cfg.redis_url = "http://127.0.0.1:1".into();
    retired.cfg.redis_token = "unused".into();
    retired.cfg.import_redis_quota = false;
    assert_eq!(
        Bucket::new(Kind::Chat, "new".into())
            .used(&retired)
            .await
            .unwrap(),
        0
    );
}

async fn check_messages(pool: &sqlx::PgPool) {
    sqlx::query("INSERT INTO guestbook_messages (id, parent_id, channel, status, nickname, content, ip_hash, user_agent_hash, content_hash)
        SELECT id, parent, channel, status, 'nick', id::text, 'ip', 'agent', 'hash'
        FROM (VALUES (1,0,'guestbook','visible'), (2,1,'guestbook','visible'),
         (3,1,'guestbook','hidden'), (4,2,'guestbook','visible'), (5,1,'other','visible'),
         (6,3,'guestbook','visible'), (7,1,'guestbook','deleted'), (8,0,'guestbook','visible'),
         (9,1,'guestbook','visible')) m(id,parent,channel,status)").execute(pool).await.unwrap();
    let (items, n) = crate::guestbook::load_page(pool, "guestbook", 2, 1, false)
        .await
        .unwrap();
    assert_eq!(n, 2);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["replyCount"], 3);
    assert_eq!(items[0]["replies"][0]["replies"][0]["id"], 4);
    assert_eq!(items[0]["replies"][1]["id"], 9);
    assert!(items[0].get("userAgentHash").is_none());
    let (items, _) = crate::guestbook::load_page(pool, "guestbook", 1, 2, true)
        .await
        .unwrap();
    assert_eq!(items[0]["id"], 8);
    assert_eq!(items[1]["replyCount"], 5);
    assert_eq!(items[1]["replies"][1]["status"], "hidden");
    assert!(guestbook_rate(pool, None, "ip", "agent").await.is_err());
    assert!(guestbook_rate(pool, None, "ip", "other").await.is_ok());
    assert!(guestbook_duplicate(pool, None, "ip", "hash").await.is_err());
    sqlx::query(
        "INSERT INTO users (id,email,password_hash) VALUES (1,'sample@example.test','unused')",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO guestbook_messages (id, user_id, nickname, content, is_login_user, content_hash)
        SELECT i+9, 1, 'nick', i::text, true, 'hash' FROM generate_series(1,10) i").execute(pool).await.unwrap();
    assert!(guestbook_rate(pool, Some(1), "", "").await.is_err());
    assert!(guestbook_duplicate(pool, Some(1), "", "hash")
        .await
        .is_err());
}

async fn check_content(state: &AppState, pool: &sqlx::PgPool) {
    assert!(crate::site_store::census(pool)
        .await
        .unwrap()
        .first_at
        .is_none());
    sqlx::query("INSERT INTO site_entries (kind,title,body)
        VALUES ('article','first',repeat('文',5000)), ('journal','b','hi there'),('article','third','abc')")
        .execute(pool).await.unwrap();
    let items = hot_items(
        pool,
        "article",
        vec![("3".into(), 9.), ("2".into(), 8.), ("1".into(), 6.)],
    )
    .await
    .unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["title"], "third");
    assert_eq!(items[1]["url"], "/blog/1");
    let summary = || ContentQuery {
        view: Some("summary".into()),
    };
    let articles = json_ok(content_items(state, Some("article"), summary()).await).await;
    let article = &articles["items"][1];
    assert_eq!(article["excerpt"], "文".repeat(120));
    assert!(article.get("body").is_none());
    let journal = json_ok(content_items(state, Some("journal"), summary()).await).await;
    assert_eq!(journal["items"][0]["words"], 7);
    let recent = json_ok(content_items(state, None, summary()).await).await;
    assert_eq!(recent["items"][2]["excerpt"], "文".repeat(42));
    let full = json_ok(content_items(state, Some("article"), ContentQuery::default()).await).await;
    assert_eq!(full["items"][1]["body"], "文".repeat(5000));
    let get =
        |kind: &str| content_detail(State(state.clone()), Path((kind.to_string(), "1".into())));
    assert_eq!(
        json_ok(get("article").await).await["item"],
        full["items"][1]
    );
    assert_eq!(get("journal").await.status(), StatusCode::NOT_FOUND);
    assert_eq!(get("unknown").await.status(), StatusCode::NOT_FOUND);
    let stats = crate::site_store::census(pool).await.unwrap();
    assert_eq!(stats.kinds[0].words, 5003);
    assert_eq!(stats.first_at, stats.last_at);
    sqlx::query(r#"INSERT INTO site_entries(kind,extra) VALUES
        ('friend','{"url":"https://EXAMPLE.test/site/"}'),('project','{"url":"https://other.test/"}')"#)
        .execute(pool).await.unwrap();
    assert!(
        crate::site_store::friend_exists(pool, "https://example.test/site")
            .await
            .unwrap()
    );
    assert!(
        !crate::site_store::friend_exists(pool, "https://other.test")
            .await
            .unwrap()
    );
    eprintln!(
        "article payload: {} B full, {} B summary",
        full.to_string().len(),
        articles.to_string().len()
    );
}

async fn check_maintenance(state: &AppState, pool: &sqlx::PgPool) {
    sqlx::raw_sql(
        "INSERT INTO sessions (id,user_id,expires_at)
        SELECT n::text,1,now()-interval '1 day' FROM generate_series(1,1001) n;
        INSERT INTO sessions VALUES ('live',1,false,now()+interval '1 day');
        INSERT INTO login_challenges VALUES ('old',1,now()-interval '1 day');
        INSERT INTO ai_chat_hourly (bucket) VALUES ('2000-01-01T00');
        INSERT INTO ai_chat_quota(identity_key,quota_date) VALUES ('old','2000-01-01');
        INSERT INTO ai_image_quota(identity_key,quota_date) VALUES ('old','2000-01-01');
        INSERT INTO security_audit_logs(action,created_at) VALUES ('keep','2000-01-01');",
    )
    .execute(pool)
    .await
    .unwrap();
    let counts = crate::jobs::maintain(state).await.unwrap();
    assert_eq!(counts, json!({"sessions":1000,"challenges":1,"hourly":1}));
    let mut enabled = state.clone();
    enabled.cfg.quota_retention_days = Some(30);
    let counts = crate::jobs::maintain(&enabled).await.unwrap();
    assert_eq!(
        counts,
        json!({"sessions":1,"challenges":0,"hourly":0,"ai_chat_quota":1,"ai_image_quota":1})
    );
    let retained: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE id='live')
        AND EXISTS(SELECT 1 FROM ai_chat_daily) AND EXISTS(SELECT 1 FROM security_audit_logs)
        AND EXISTS(SELECT 1 FROM ai_chat_quota) AND EXISTS(SELECT 1 FROM ai_image_quota)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(retained);
}

// PostgreSQL 真库 + 本地 HTTP 记录器；不连接外部向量服务。
async fn check_index(state: &AppState, pool: &sqlx::PgPool) {
    let mut state = state.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    state.cfg.vector_uri = format!("http://{}", listener.local_addr().unwrap());
    state.cfg.vector_token = "test".into();
    state.http = reqwest::Client::builder().no_proxy().build().unwrap();
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = calls.clone();
    let mock = Router::new().fallback(post(
        move |uri: axum::http::Uri, Json(payload): Json<Value>| {
            let log = log.clone();
            async move {
                if uri.path().contains("/entities/") {
                    log.lock().unwrap().push((uri.path().to_owned(), payload));
                }
                Json(json!({"code":0}))
            }
        },
    ));
    let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let drain = || std::mem::take(&mut *calls.lock().unwrap());
    assert_eq!(crate::jobs::index_entry(&state, 1).await.unwrap(), 8);
    let requests = drain();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0, "/v2/vectordb/entities/upsert");
    let first = &requests[0].1["data"][0];
    assert_eq!(first["id"], "entry:1:0");
    assert_eq!(first["url"], "/blog/1");
    assert!(crate::site_store::delete(pool, 1, "article").await.unwrap());
    assert_eq!(crate::jobs::index_entry(&state, 1).await.unwrap(), 0);
    let requests = drain();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].1["filter"], r#"id like "entry:1:%""#);
    sqlx::raw_sql("INSERT INTO site_entries(kind,title,body) SELECT 'journal','title','note' FROM generate_series(1,32);
        INSERT INTO ai_images(prompt,image_url) SELECT 'p','url' FROM generate_series(1,40);")
        .execute(pool).await.unwrap();
    assert_eq!(crate::jobs::index_entries(&state).await.unwrap(), 34);
    let requests = drain();
    assert_eq!(requests[1].1["data"][0]["url"], "/build/post/2");
    assert_eq!(requests[2].1["data"].as_array().unwrap().len(), 2);
    assert_eq!(crate::jobs::index_images(&state).await.unwrap(), 102);
    let requests = drain();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1].1["data"].as_array().unwrap().len(), 100);
    assert_eq!(requests[2].1["data"][1]["id"], "image:102");
    server.abort();
    let _ = server.await;
}
