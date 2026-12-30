import { cosAsset } from "./cosAsset.js";

export const defaultSiteAvatarUrl = cosAsset("avatars/20261119042537-f3a562e0.jpg");

function validHttpUrl(raw) {
  const avatar = typeof raw === "string" ? raw.trim() : "";
  try {
    const url = new URL(avatar);
    if (url.protocol === "http:" || url.protocol === "https:") return avatar;
  } catch {
    return "";
  }
  return "";
}

export function siteAvatarFromProfile(data) {
  return validHttpUrl(data?.avatar) || defaultSiteAvatarUrl;
}

export function siteDisplayNameFromProfile(data) {
  const name = typeof data?.displayName === "string" ? data.displayName.trim() : "";
  return name;
}

/** 头像更换的全站广播：同页听事件，跨标签页听 storage。 */
export const AVATAR_UPDATED_EVENT = "blog-avatar-updated";
export const AVATAR_REV_KEY = "spume-avatar-rev";

export function notifyAvatarUpdated(user) {
  try {
    window.dispatchEvent(new CustomEvent(AVATAR_UPDATED_EVENT, { detail: { user } }));
    window.dispatchEvent(new CustomEvent("blog-auth-profile-updated", { detail: { user } }));
  } catch {
    /* 非浏览器环境忽略 */
  }
  try {
    localStorage.setItem(AVATAR_REV_KEY, String(Date.now()));
  } catch {
    /* 存储不可用时只靠同页事件 */
  }
}

/** 订阅头像更换（同页事件 + 跨标签页 storage），返回取消函数。 */
export function onAvatarUpdated(callback) {
  const handler = () => callback();
  const storageHandler = (event) => {
    if (event.key === AVATAR_REV_KEY) callback();
  };
  window.addEventListener(AVATAR_UPDATED_EVENT, handler);
  window.addEventListener("storage", storageHandler);
  return () => {
    window.removeEventListener(AVATAR_UPDATED_EVENT, handler);
    window.removeEventListener("storage", storageHandler);
  };
}

let siteProfileCache = null;

/** 取站长公开头像与昵称，带缓存；失败或空结果不长留缓存，头像更换后自动失效重取。 */
export function fetchSiteProfile({ force = false } = {}) {
  if (siteProfileCache && !force) return siteProfileCache;
  const request = fetch("/api/site/avatar", {
    headers: { Accept: "application/json" },
    cache: "no-store",
  })
    .then((res) => (res.ok ? res.json() : null))
    .then((data) => {
      const hasValidAvatar = Boolean(validHttpUrl(data?.avatar));
      if (!hasValidAvatar && siteProfileCache === request) {
        siteProfileCache = null;
      }
      return {
        avatar: siteAvatarFromProfile(data),
        displayName: siteDisplayNameFromProfile(data),
      };
    })
    .catch(() => {
      if (siteProfileCache === request) siteProfileCache = null;
      return { avatar: defaultSiteAvatarUrl, displayName: "" };
    });
  siteProfileCache = request;
  return request;
}

export function invalidateSiteProfile() {
  siteProfileCache = null;
}
