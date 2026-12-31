-- 应用端在空库或小库的迁移事务内执行。大库请先按 README 在线建索引。
CREATE INDEX IF NOT EXISTS guestbook_thread_idx
  ON guestbook_messages (channel, parent_id, id DESC) INCLUDE (status);
CREATE INDEX IF NOT EXISTS guestbook_user_time_idx
  ON guestbook_messages (user_id, created_at DESC) WHERE user_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS guestbook_guest_time_idx
  ON guestbook_messages (ip_hash, user_agent_hash, created_at DESC) WHERE is_login_user = false;
CREATE INDEX IF NOT EXISTS guestbook_unread_idx
  ON guestbook_messages (id DESC) WHERE status = 'visible' AND owner_read_at IS NULL;
CREATE INDEX IF NOT EXISTS ai_images_gallery_idx ON ai_images (created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS site_entries_recent_idx ON site_entries (created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS site_entries_friend_url_idx
  ON site_entries USING hash (lower(rtrim(extra->>'url', '/'))) WHERE kind = 'friend';
CREATE INDEX IF NOT EXISTS sessions_expiry_idx ON sessions (expires_at);
CREATE INDEX IF NOT EXISTS login_challenges_expiry_idx ON login_challenges (expires_at);
-- 配额主键以用户开头，按日期批量维护需要独立的日期索引。
CREATE INDEX IF NOT EXISTS ai_chat_quota_date_idx ON ai_chat_quota (quota_date);
CREATE INDEX IF NOT EXISTS ai_image_quota_date_idx ON ai_image_quota (quota_date);
