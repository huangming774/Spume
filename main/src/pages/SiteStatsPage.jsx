import { useEffect, useMemo, useState } from "react";
import { fetchChatStats } from "../services/chatStatsApi";
import "./site-stats.css";

const KIND_LABELS = {
  article: "文章",
  journal: "建站日志",
  about: "关于我",
  gallery: "相册",
  moment: "碎语",
  bili: "哔哩",
  project: "星空馆",
  friend: "友链",
};

const formatCount = (value) => new Intl.NumberFormat("zh-CN").format(Number(value) || 0);

const daysSince = (iso) => {
  if (!iso) return null;
  const then = new Date(iso).getTime();
  if (Number.isNaN(then)) return null;
  return Math.max(0, Math.floor((Date.now() - then) / 86400000));
};

const runningDays = (iso) => {
  const age = daysSince(iso);
  return age == null ? 0 : age + 1;
};

const chartPath = (rows, pick, width, height) => {
  if (!rows.length) return "";
  const peak = Math.max(1, ...rows.map(pick));
  const step = rows.length === 1 ? 0 : width / (rows.length - 1);
  return rows
    .map((row, index) => {
      const x = 8 + index * step * ((width - 16) / width);
      const y = height - 18 - (pick(row) / peak) * (height - 36);
      return `${index === 0 ? "M" : "L"} ${x.toFixed(1)} ${y.toFixed(1)}`;
    })
    .join(" ");
};

const SiteStatsPage = () => {
  const [census, setCensus] = useState(null);
  const [censusError, setCensusError] = useState("");
  const [stats, setStats] = useState(null);
  const [days, setDays] = useState(30);
  const [error, setError] = useState("");

  useEffect(() => {
    let active = true;
    fetch("/api/site/stats")
      .then((response) => (response.ok ? response.json() : Promise.reject(new Error("内容统计暂时读不到"))))
      .then((data) => {
        if (active) setCensus(data);
      })
      .catch((cause) => {
        if (active) setCensusError(cause.message || "内容统计暂时读不到");
      });
    return () => {
      active = false;
    };
  }, []);

  useEffect(() => {
    let active = true;
    setError("");
    fetchChatStats(days)
      .then((data) => {
        if (active) setStats(data);
      })
      .catch((cause) => {
        if (active) setError(cause.message || "统计暂时读不到");
      });
    return () => {
      active = false;
    };
  }, [days]);

  const kinds = census?.kinds || [];
  const countOf = (kind) => kinds.find((item) => item.kind === kind)?.count || 0;
  const words = kinds.reduce((total, item) => total + (item.words || 0), 0);
  const daily = stats?.daily || [];
  const line = useMemo(() => chartPath(daily, (row) => row.total || 0, 960, 220), [daily]);
  const area = line ? `${line} L 952 202 L 8 202 Z` : "";
  const peakKind = Math.max(1, ...kinds.map((item) => item.count || 0));

  return (
    <section className="site-stats" aria-labelledby="site-stats-title">
      <div className="site-stats__wrap">
        <header className="site-stats__hero">
          <p className="site-stats__kicker">
            <span className="site-stats__signal" aria-hidden="true" />
            SPUME / SITE STATS
          </p>
          <h1 id="site-stats-title">站点统计</h1>
          <p className="site-stats__lead">
            这里是本站已经发布的内容和 AI 提问记录。不记录可以认出某个人的信息。
          </p>
        </header>

        <section className="site-stats__cards" aria-label="站点概览">
          <article className="site-stats__card site-stats__card--blue">
            <small>POSTS</small>
            <strong>{formatCount(countOf("article"))}</strong>
            <span>文章</span>
            <em>已发布到博客</em>
          </article>
          <article className="site-stats__card site-stats__card--mint">
            <small>JOURNAL</small>
            <strong>{formatCount(countOf("journal"))}</strong>
            <span>建站日志</span>
            <em>已发布的记录</em>
          </article>
          <article className="site-stats__card site-stats__card--gold">
            <small>WORDS</small>
            <strong>{formatCount(words)}</strong>
            <span>总字数</span>
            <em>按正文长度估算</em>
          </article>
          <article className="site-stats__card site-stats__card--rose">
            <small>RUNNING</small>
            <strong>{formatCount(runningDays(census?.firstAt))}</strong>
            <span>运行天数</span>
            <em>
              {daysSince(census?.lastAt) == null
                ? "还没有发布"
                : daysSince(census?.lastAt) === 0
                  ? "今天有更新"
                  : `${daysSince(census?.lastAt)} 天前更新`}
            </em>
          </article>
        </section>

        <section className="site-stats__panel" aria-labelledby="stats-pulse-title">
          <header>
            <div>
              <p className="site-stats__kicker">TRAFFIC / SIGNAL</p>
              <h2 id="stats-pulse-title">提问脉冲</h2>
              <p>每天的 AI 提问次数，按北京时间汇总。</p>
            </div>
            <div className="site-stats__ranges" role="group" aria-label="选择统计时间范围">
              {[7, 30, 90].map((range) => (
                <button
                  key={range}
                  type="button"
                  aria-pressed={days === range}
                  onClick={() => setDays(range)}
                >
                  {range} 天
                </button>
              ))}
            </div>
          </header>
          {daily.length ? (
            <svg className="site-stats__chart" viewBox="0 0 960 220" role="img" aria-label="提问趋势">
              <path d={area} fill="rgba(116,192,252,0.18)" />
              <path d={line} fill="none" stroke="#74c0fc" strokeWidth="3" />
            </svg>
          ) : (
            <p className="site-stats__empty">{error || "这段时间还没有提问记录。"}</p>
          )}
          <div className="site-stats__legend">
            <span>近 {days} 天共 {formatCount(stats?.summary?.periodTotal || 0)} 次</span>
            <span>成功 {formatCount(stats?.summary?.periodSuccess || 0)} 次</span>
          </div>
        </section>

        <section className="site-stats__panel" aria-labelledby="stats-kinds-title">
          <header>
            <div>
              <p className="site-stats__kicker">CONTENT / MIX</p>
              <h2 id="stats-kinds-title">内容构成</h2>
              <p>各栏目已经写入数据库的条目。</p>
            </div>
          </header>
          {kinds.length ? (
            <div className="site-stats__kinds">
              {kinds.map((item) => (
                <div className="site-stats__kind" key={item.kind}>
                  <span>{KIND_LABELS[item.kind] || item.kind}</span>
                  <b style={{ width: `${Math.max(8, (item.count / peakKind) * 100)}%` }} />
                  <strong>{formatCount(item.count)}</strong>
                </div>
              ))}
            </div>
          ) : (
            <p className="site-stats__empty">
              {censusError || (census ? "还没有发布内容。" : "正在读取内容统计…")}
            </p>
          )}
        </section>
      </div>
    </section>
  );
};

export default SiteStatsPage;
