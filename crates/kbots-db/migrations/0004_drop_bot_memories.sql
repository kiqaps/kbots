-- Replace legacy SQLite FTS5 bot_memories with host-side OptMem workspaces
DROP TRIGGER IF EXISTS bot_memories_ai;
DROP TRIGGER IF EXISTS bot_memories_ad;
DROP TRIGGER IF EXISTS bot_memories_au;
DROP TABLE IF EXISTS bot_memories_fts;
DROP TABLE IF EXISTS bot_memories;
