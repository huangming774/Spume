import assert from "node:assert/strict";
import test from "node:test";
import {
  asConsoleUpdates,
  asJournal,
  asPosts,
  loadEntries,
  loadEntry,
  loadRecentEntries,
  notifyEntriesChanged,
} from "./siteEntries.js";

test("only long-form lists and recent updates use the summary projection", async (t) => {
  const urls = [];
  const item = { id: 12, kind: "article", excerpt: "标题摘要" };
  t.mock.method(globalThis, "fetch", async (url) => {
    urls.push(url);
    return Response.json({ items: [item] });
  });
  assert.equal(asPosts(await loadEntries("article"))[0].description, "标题摘要");
  await loadEntries("journal");
  await loadEntries("moment");
  assert.equal(asConsoleUpdates(await loadRecentEntries())[0].text, "标题摘要");
  assert.deepEqual(urls, [
    "/api/content/article?view=summary",
    "/api/content/journal?view=summary",
    "/api/content/moment",
    "/api/content?view=summary",
  ]);
});

test("journal uses the complete character count even with an abbreviated list", () => {
  const [summary] = asJournal([{ id: 2, words: 801, excerpt: "摘要" }]);
  assert.equal(summary.words, "801");
  assert.equal(summary.minutes, "3");
  assert.equal(summary.excerpt_zh, "摘要");
  assert.equal(summary.bodyHtmlZh, "");
  const [detail] = asJournal([{ id: 2, body: "甲 乙\n\n<丙>" }]);
  assert.equal(detail.words, "5");
  assert.equal(detail.bodyHtmlZh, "<p>甲 乙</p><p>&lt;丙&gt;</p>");
});

test("detail reads only one numeric id; bad slugs do not fetch lists", async (t) => {
  const fetch = t.mock.method(globalThis, "fetch", async (url) =>
    url.endsWith("/12") ? Response.json({ item: { id: 12, body: "完整正文" } }) : new Response(null, { status: 404 }),
  );
  for (const slug of ["", "a.md", "0", "-1", "../2"]) {
    assert.equal(await loadEntry("article", slug), null);
  }
  assert.equal((await loadEntry("article", "12")).body, "完整正文");
  assert.equal(await loadEntry("journal", "13"), null);
  assert.deepEqual(fetch.mock.calls.map(({ arguments: [url] }) => url), [
    "/api/content/article/12",
    "/api/content/journal/13",
  ]);
});

test("change events carry the affected kind and still allow broadcast", (t) => {
  const original = globalThis.window;
  globalThis.window = new EventTarget();
  t.after(() => {
    if (original === undefined) delete globalThis.window;
    else globalThis.window = original;
  });
  const kinds = [];
  window.addEventListener("site-entries-changed", (event) => kinds.push(event.detail.kind));
  notifyEntriesChanged("gallery");
  notifyEntriesChanged();
  assert.deepEqual(kinds, ["gallery", undefined]);
});
