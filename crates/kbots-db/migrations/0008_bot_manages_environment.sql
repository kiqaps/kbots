-- Allow bots to manage the entire kbots workspace environment (#127)
ALTER TABLE bots ADD COLUMN manages_environment INTEGER NOT NULL DEFAULT 0;
