import test from "node:test";
import assert from "node:assert/strict";

import {
  defaultSiteAvatarUrl,
  fetchSiteProfile,
  invalidateSiteProfile,
  siteAvatarFromProfile,
} from "./siteAvatar.js";

test("uses a stored public avatar and otherwise keeps the published default", () => {
  assert.equal(
    siteAvatarFromProfile({ avatar: "https://fs.964643.xyz/avatars/face.png" }),
    "https://fs.964643.xyz/avatars/face.png",
  );
  assert.equal(siteAvatarFromProfile({ avatar: "" }), defaultSiteAvatarUrl);
  assert.equal(siteAvatarFromProfile({ avatar: "javascript:alert(1)" }), defaultSiteAvatarUrl);
  assert.equal(siteAvatarFromProfile(null), defaultSiteAvatarUrl);
  assert.match(
    defaultSiteAvatarUrl,
    /^https:\/\/fs\.964643\.xyz\/avatars\/20261119042537-f3a562e0\.jpg$/,
  );
});

test("does not cache empty or failed site avatar lookups", async () => {
  const originalFetch = globalThis.fetch;
  let calls = 0;
  try {
    invalidateSiteProfile();
    globalThis.fetch = async () => {
      calls += 1;
      if (calls === 1) {
        return { ok: true, json: async () => ({ avatar: "", displayName: "" }) };
      }
      return {
        ok: true,
        json: async () => ({
          avatar: "https://fs.964643.xyz/avatars/new.jpg",
          displayName: "Spume",
        }),
      };
    };

    const first = await fetchSiteProfile();
    assert.equal(first.avatar, defaultSiteAvatarUrl);

    const second = await fetchSiteProfile();
    assert.equal(second.avatar, "https://fs.964643.xyz/avatars/new.jpg");
    assert.equal(calls, 2);
  } finally {
    invalidateSiteProfile();
    globalThis.fetch = originalFetch;
  }
});
