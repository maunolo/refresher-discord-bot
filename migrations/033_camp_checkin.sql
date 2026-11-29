-- The camp's check-in message: players press Entrar na fila / Sair da fila on it, in a text
-- channel of the server's choosing. Once a camp has one (`camps.checkin_channel_id`), matches
-- only take players who are in (`camp_players.checked_in`).
ALTER TABLE guild_settings ADD COLUMN checkin_channel_id INTEGER;
ALTER TABLE camps ADD COLUMN checkin_channel_id INTEGER;
ALTER TABLE camps ADD COLUMN checkin_message_id INTEGER;
ALTER TABLE camp_players ADD COLUMN checked_in INTEGER NOT NULL DEFAULT 0;
