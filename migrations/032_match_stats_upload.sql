-- A match's data from its replay (crates/dem-stats), uploaded by an admin when the Deadlock API
-- won't give it: the API's metadata shape, which the stats worker turns into the scoreboard.
ALTER TABLE match_stats ADD COLUMN uploaded TEXT;
