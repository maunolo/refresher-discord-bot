use anyhow::{anyhow, Result};
use rand::rngs::StdRng;
use rand::SeedableRng;
use sqlx::{sqlite::SqliteConnectOptions, SqlitePool, Transaction, Sqlite};
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use std::collections::HashMap;

use crate::draft::{CreatedDraft, DraftView};
use crate::queue::{self, CampLayout, Candidate, QueuePlayer, Role, Seat, TeamSplit};
use crate::settings::GuildSettings;

#[derive(Clone, Debug)]
pub struct CampRow {
    pub id: String,
    pub guild_id: i64,
    pub channel_id: i64,
    pub board_message_id: Option<i64>,
    pub target_size: i64,
    pub match_size: i64,
    pub status: String,
    pub match_count: i64,
    /// In the finals: every new match is played by the top of the ranking (`next_finalists`),
    /// one at a time, instead of the front of the queue.
    pub finals: bool,
    /// Where the camp's check-in message is (`start_checkin`). Set, matches only take players
    /// who pressed Entrar na fila.
    pub checkin_channel_id: Option<i64>,
    pub checkin_message_id: Option<i64>,
}

/// What `CAMP_COLUMNS` reads, in its order.
type CampColumns = (String, i64, i64, Option<i64>, i64, i64, String, i64, bool, Option<i64>, Option<i64>);

/// The columns a `CampRow` reads, for `SELECT {CAMP_COLUMNS} FROM camps`.
const CAMP_COLUMNS: &str = "id, guild_id, channel_id, board_message_id, target_size, match_size, status, match_count,
     finals != 0, checkin_channel_id, checkin_message_id";

impl CampRow {
    pub fn layout(&self) -> CampLayout {
        CampLayout::from_match_size(self.match_size)
    }

    /// The camp has a check-in message: matches only take players who are in.
    pub fn checkin(&self) -> bool {
        self.checkin_channel_id.is_some()
    }
}

#[derive(Clone, Debug)]
pub struct PlayerRow {
    pub user_id: i64,
    pub points: i64,
    pub location: String,
    pub queue_position: Option<i64>,
    /// Finished matches in the camp: whoever played fewer plays first, and ranks higher among
    /// equal points.
    pub matches_played: i64,
    pub s_rank: bool,
    /// Above S rank: captains their team, two a team of a match at most.
    pub ss_rank: bool,
    /// Set per server, so it carries over from earlier camps.
    pub role: Option<Role>,
    /// Taken out of the camp by an admin: never queued or picked again. Still in their match if
    /// they were in one (location `match_N`), `removed` once it ends.
    pub removed: bool,
    /// Pressed Entrar na fila on the check-in message (or an admin put them in). Only counts while
    /// the camp has check-in: then matches take only these players.
    pub checked_in: bool,
}

impl PlayerRow {
    pub fn seat(&self) -> Seat {
        Seat {
            user_id: self.user_id,
            points: self.points,
            s_rank: self.s_rank,
            ss_rank: self.ss_rank,
            role: self.role,
        }
    }

    pub fn candidate(&self) -> Candidate {
        Candidate {
            seat: self.seat(),
            matches_played: self.matches_played,
        }
    }
}

#[derive(Clone, Debug, sqlx::FromRow)]
#[allow(dead_code)]
pub struct MatchRow {
    pub id: String,
    pub slot: i64,
    pub status: String,
    pub refresh_used: bool,
    pub message_id: Option<i64>,
    pub party_id: Option<String>,
    pub party_code: Option<String>,
    pub winner_side: Option<String>,
    pub is_final: bool,
    /// Public spectator link. Set once the draft starts.
    pub draft_url: Option<String>,
    /// The captains' invite link: whoever opens it can take a slot on either side.
    pub draft_join_url: Option<String>,
    /// An admin ended the refresh vote early and kept the teams.
    pub vote_closed_by_admin: bool,
    /// The draft started without the draft tool: the admin shares the draft link themselves.
    pub draft_manual: bool,
    /// An admin ended the refresh vote early by re-sorting the teams.
    pub refreshed_by_admin: bool,
    /// Picked by the admin with the result; breaks ties in points in the final ranking.
    pub mvp_user_id: Option<i64>,
    /// What each player of the winning side earns, set when the match is created.
    pub win_points: i64,
    /// What each player of the losing side earns.
    pub loss_points: i64,
}

/// The most points a match can give each player, for a win or a loss.
pub const MAX_MATCH_POINTS: i64 = 10;

/// What a match gives each player: `win` to the winning side, `loss` to the losing one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MatchPoints {
    pub win: i64,
    pub loss: i64,
}

impl Default for MatchPoints {
    fn default() -> Self {
        Self { win: 1, loss: 0 }
    }
}

impl MatchPoints {
    pub fn check(self) -> Result<Self> {
        for (what, points) in [("a vitória", self.win), ("a derrota", self.loss)] {
            if !(0..=MAX_MATCH_POINTS).contains(&points) {
                return Err(anyhow!("os pontos d{what} precisam ser de 0 a {MAX_MATCH_POINTS}"));
            }
        }
        Ok(self)
    }

    /// For one player: `won` says whether their side won.
    pub fn for_side(self, won: bool) -> i64 {
        if won {
            self.win
        } else {
            self.loss
        }
    }
}

/// What the camp's newest match gives, the starting values for the next one; 1 and 0 before any.
pub async fn last_match_points(pool: &SqlitePool, camp_id: &str) -> Result<MatchPoints> {
    let row: Option<(i64, i64)> = sqlx::query_as(
        "SELECT win_points, loss_points FROM camp_matches WHERE camp_id = ? ORDER BY rowid DESC LIMIT 1",
    )
    .bind(camp_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(win, loss)| MatchPoints { win, loss }).unwrap_or_default())
}

/// `FROM` a camp's players (`p`) with their server roles (`r.role`, `NULL` when unset).
const PLAYERS_WITH_ROLES: &str = "FROM camp_players p
     JOIN camps c ON c.id = p.camp_id
     LEFT JOIN guild_player_roles r ON r.guild_id = c.guild_id AND r.user_id = p.user_id";

/// Whether player `p` (of camp `c`, as in `PLAYERS_WITH_ROLES`) can be picked for a match: always,
/// unless the camp has check-in and they aren't in.
const PICKABLE: &str = "(c.checkin_channel_id IS NULL OR p.checked_in != 0)";

/// Finished matches of the camp that player `p` played.
const MATCHES_PLAYED: &str = "(SELECT COUNT(*) FROM camp_match_players mp JOIN camp_matches m ON m.id = mp.match_id
      WHERE m.camp_id = p.camp_id AND m.status = 'completed' AND mp.user_id = p.user_id)";

/// What a match seats of a player (`p`, with `r.role`), for `SELECT {SEAT_COLUMNS}, … {PLAYERS_WITH_ROLES}`;
/// `candidate` reads it.
fn seat_columns() -> String {
    format!("p.user_id, p.points, p.is_s_rank, p.is_ss_rank, r.role, {MATCHES_PLAYED}")
}

type SeatColumns = (i64, i64, i64, i64, Option<String>, i64);

fn candidate((user_id, points, s_rank, ss_rank, role, matches_played): SeatColumns) -> Candidate {
    Candidate {
        seat: Seat {
            user_id,
            points,
            s_rank: s_rank != 0,
            ss_rank: ss_rank != 0,
            role: role.as_deref().and_then(Role::parse),
        },
        matches_played,
    }
}

/// Finished matches of a camp per player who played any.
async fn matches_played_in_tx(tx: &mut Transaction<'_, Sqlite>, camp_id: &str) -> Result<HashMap<i64, i64>> {
    let rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT mp.user_id, COUNT(*) FROM camp_match_players mp
         JOIN camp_matches m ON m.id = mp.match_id
         WHERE m.camp_id = ? AND m.status = 'completed'
         GROUP BY mp.user_id",
    )
    .bind(camp_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.into_iter().collect())
}

/// The columns a `MatchRow` reads, for `SELECT {MATCH_COLUMNS} FROM camp_matches m`.
const MATCH_COLUMNS: &str = "m.id, m.slot, m.status, m.refresh_used, m.message_id, m.party_id, m.party_code,
     m.winner_side, m.is_final, m.draft_url, m.draft_join_url, m.vote_closed_by_admin,
     m.draft_manual, m.refreshed_by_admin, m.mvp_user_id, m.win_points, m.loss_points";

impl MatchRow {
    pub fn points(&self) -> MatchPoints {
        MatchPoints {
            win: self.win_points,
            loss: self.loss_points,
        }
    }

    /// The draft step happened, on the draft tool or by hand.
    pub fn draft_started(&self) -> bool {
        self.draft_url.is_some() || self.draft_manual
    }
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct MatchPlayerRow {
    pub user_id: i64,
    pub side: String,
    pub points_after: Option<i64>,
    pub is_captain: bool,
}

#[derive(Clone, Debug)]
pub struct RefreshVote {
    pub user_id: i64,
    pub refresh: bool,
}

#[derive(Clone, Debug)]
pub struct OpenMatch {
    pub row: MatchRow,
    pub players: Vec<MatchPlayerRow>,
    pub votes: Vec<RefreshVote>,
}

#[derive(Clone, Debug)]
pub struct CampState {
    pub camp: CampRow,
    pub players: Vec<PlayerRow>,
    pub open_matches: Vec<OpenMatch>,
}

impl CampState {
    pub fn queued_count(&self) -> usize {
        self.players.iter().filter(|p| p.location == "queued").count()
    }

    /// Whether a match can take this player: always, unless the camp has check-in and they
    /// aren't in.
    pub fn pickable(&self, player: &PlayerRow) -> bool {
        !self.camp.checkin() || player.checked_in
    }

    /// Queued players a match can take.
    pub fn pickable_queued_count(&self) -> usize {
        self.players
            .iter()
            .filter(|p| p.location == "queued" && self.pickable(p))
            .count()
    }

    /// In the finals, one match at a time, with nobody in another one.
    pub fn can_create_match(&self) -> bool {
        let need = self.camp.layout().match_size;
        if self.camp.status != "running" {
            return false;
        }
        if self.camp.finals {
            let finalists = self.active_players().filter(|p| self.pickable(p)).count();
            return self.open_matches.is_empty() && finalists >= need;
        }
        self.open_matches.len() < 2 && self.pickable_queued_count() >= need
    }

    pub fn can_enter_finals(&self) -> bool {
        self.camp.status == "running"
            && !self.camp.finals
            && self.camp.match_count >= 1
            && self.active_players().count() >= self.camp.layout().match_size
    }

    /// Not while a finals match is open.
    pub fn can_leave_finals(&self) -> bool {
        self.camp.status == "running" && self.camp.finals && !self.open_matches.iter().any(|m| m.row.is_final)
    }

    /// Everyone but the players an admin removed.
    pub fn active_players(&self) -> impl Iterator<Item = &PlayerRow> {
        self.players.iter().filter(|p| !p.removed)
    }
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_secs() as i64
}

pub async fn connect(database_url: &str) -> Result<SqlitePool> {
    let options = SqliteConnectOptions::from_str(database_url)?.create_if_missing(true);
    let pool = SqlitePool::connect_with(options).await?;
    migrate(&pool).await?;
    Ok(pool)
}

pub async fn migrate(pool: &SqlitePool) -> Result<()> {
    sqlx::migrate!("../../migrations").run(pool).await?;
    Ok(())
}

async fn generate_unique_id(tx: &mut Transaction<'_, Sqlite>) -> Result<String> {
    for _ in 0..16 {
        let id = queue::generate_camp_id(&mut rand::thread_rng());
        let exists: Option<i64> = sqlx::query_scalar("SELECT 1 FROM camps WHERE id = ?")
            .bind(&id)
            .fetch_optional(&mut **tx)
            .await?;
        if exists.is_none() {
            return Ok(id);
        }
    }
    Err(anyhow!("não foi possível gerar um ID único para o camp"))
}

async fn generate_unique_match_id(tx: &mut Transaction<'_, Sqlite>) -> Result<String> {
    for _ in 0..16 {
        let id = queue::generate_camp_id(&mut rand::thread_rng());
        let exists: Option<i64> = sqlx::query_scalar("SELECT 1 FROM camp_matches WHERE id = ?")
            .bind(&id)
            .fetch_optional(&mut **tx)
            .await?;
        if exists.is_none() {
            return Ok(id);
        }
    }
    Err(anyhow!("não foi possível gerar um ID único para a partida"))
}

pub async fn create_camp(
    pool: &SqlitePool,
    guild_id: i64,
    channel_id: i64,
    target_size: i64,
    match_size: i64,
) -> Result<CampRow> {
    let mut tx = pool.begin().await?;
    let id = generate_unique_id(&mut tx).await?;
    let ts = now();
    sqlx::query(
        "INSERT INTO camps (id, guild_id, channel_id, target_size, match_size, status, match_count, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, 'signup', 0, ?, ?)",
    )
    .bind(&id)
    .bind(guild_id)
    .bind(channel_id)
    .bind(target_size)
    .bind(match_size)
    .bind(ts)
    .bind(ts)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(CampRow {
        id,
        guild_id,
        channel_id,
        board_message_id: None,
        target_size,
        match_size,
        status: "signup".into(),
        match_count: 0,
        finals: false,
        checkin_channel_id: None,
        checkin_message_id: None,
    })
}

pub async fn set_board_message_id(pool: &SqlitePool, camp_id: &str, message_id: i64) -> Result<()> {
    sqlx::query("UPDATE camps SET board_message_id = ?, updated_at = ? WHERE id = ?")
        .bind(message_id)
        .bind(now())
        .bind(camp_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn set_match_message_id(pool: &SqlitePool, match_id: &str, message_id: i64) -> Result<()> {
    sqlx::query("UPDATE camp_matches SET message_id = ? WHERE id = ?")
        .bind(message_id)
        .bind(match_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn set_draft(pool: &SqlitePool, match_id: &str, draft: &CreatedDraft) -> Result<()> {
    let updated = sqlx::query(
        "UPDATE camp_matches
         SET draft_url = ?, draft_join_url = ?
         WHERE id = ? AND status = 'voting' AND refresh_used != 0 AND draft_url IS NULL AND draft_manual = 0",
    )
    .bind(&draft.spectator_url)
    .bind(&draft.join_url)
    .bind(match_id)
    .execute(pool)
    .await?
    .rows_affected();
    if updated == 0 {
        return Err(anyhow!("não é possível iniciar o draft desta partida"));
    }
    Ok(())
}

/// Starts the draft step without the draft tool: no links, the admin shares one themselves.
pub async fn set_manual_draft(pool: &SqlitePool, match_id: &str) -> Result<()> {
    let updated = sqlx::query(
        "UPDATE camp_matches SET draft_manual = 1
         WHERE id = ? AND status = 'voting' AND refresh_used != 0 AND draft_url IS NULL AND draft_manual = 0",
    )
    .bind(match_id)
    .execute(pool)
    .await?
    .rows_affected();
    if updated == 0 {
        return Err(anyhow!("não é possível iniciar o draft desta partida"));
    }
    Ok(())
}

pub async fn load_camp(pool: &SqlitePool, camp_id: &str) -> Result<Option<CampState>> {
    let camp = sqlx::query_as::<_, CampColumns>(&format!("SELECT {CAMP_COLUMNS} FROM camps WHERE id = ?"))
        .bind(camp_id)
        .fetch_optional(pool)
        .await?;
    let Some(c) = camp else {
        return Ok(None);
    };
    Ok(Some(assemble_state(pool, c).await?))
}

pub async fn load_active_for_guild(pool: &SqlitePool, guild_id: i64) -> Result<Option<CampState>> {
    let camp = sqlx::query_as::<_, CampColumns>(&format!(
        "SELECT {CAMP_COLUMNS} FROM camps WHERE guild_id = ? AND status IN ('signup', 'running') LIMIT 1"
    ))
    .bind(guild_id)
    .fetch_optional(pool)
    .await?;
    let Some(c) = camp else {
        return Ok(None);
    };
    Ok(Some(assemble_state(pool, c).await?))
}

#[derive(Clone, Debug)]
pub struct CampSummary {
    pub id: String,
    pub channel_id: i64,
    pub board_message_id: Option<i64>,
    pub target_size: i64,
    pub match_size: i64,
    pub status: String,
    pub match_count: i64,
    pub created_at: i64,
}

/// Every camp of a server, newest first.
pub async fn list_camps_for_guild(pool: &SqlitePool, guild_id: i64) -> Result<Vec<CampSummary>> {
    let rows = sqlx::query_as::<_, (String, i64, i64, i64, String, i64, i64, Option<i64>)>(
        "SELECT id, channel_id, target_size, match_size, status, match_count, created_at, board_message_id
         FROM camps WHERE guild_id = ? ORDER BY created_at DESC, id",
    )
    .bind(guild_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| CampSummary {
            id: r.0,
            channel_id: r.1,
            target_size: r.2,
            match_size: r.3,
            status: r.4,
            match_count: r.5,
            created_at: r.6,
            board_message_id: r.7,
        })
        .collect())
}

#[derive(Clone, Debug)]
pub struct RecentMatch {
    pub id: String,
    pub winner_side: String,
    pub is_final: bool,
    pub completed_at: i64,
    pub mvp_user_id: Option<i64>,
    pub points: MatchPoints,
    pub players: Vec<MatchPlayerRow>,
}

/// A camp's finished matches, newest first.
pub async fn recent_matches(pool: &SqlitePool, camp_id: &str, limit: i64) -> Result<Vec<RecentMatch>> {
    let rows = sqlx::query_as::<_, (String, String, i64, i64, Option<i64>, i64, i64)>(
        "SELECT id, winner_side, is_final, completed_at, mvp_user_id, win_points, loss_points FROM camp_matches
         WHERE camp_id = ? AND status = 'completed' AND winner_side IS NOT NULL AND completed_at IS NOT NULL
         ORDER BY completed_at DESC, id DESC LIMIT ?",
    )
    .bind(camp_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for (id, winner_side, is_final, completed_at, mvp_user_id, win, loss) in rows {
        let players = sqlx::query_as::<_, (i64, String, Option<i64>, i64)>(
            "SELECT user_id, side, points_after, is_captain FROM camp_match_players WHERE match_id = ?",
        )
        .bind(&id)
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|p| MatchPlayerRow {
            user_id: p.0,
            side: p.1,
            points_after: p.2,
            is_captain: p.3 != 0,
        })
        .collect();
        out.push(RecentMatch {
            id,
            winner_side,
            is_final: is_final != 0,
            completed_at,
            mvp_user_id,
            points: MatchPoints { win, loss },
            players,
        });
    }
    Ok(out)
}

/// A match with everything the admin page shows about it.
#[derive(Clone, Debug)]
pub struct MatchDetail {
    pub row: MatchRow,
    /// Finished matches only: position in the order they ended, 1 being the first.
    pub number: Option<i64>,
    pub completed_at: Option<i64>,
    pub players: Vec<MatchPlayerRow>,
    pub votes: Vec<RefreshVote>,
}

/// Every match of a camp: open ones by slot, then finished ones newest first.
pub async fn list_matches(pool: &SqlitePool, camp_id: &str) -> Result<Vec<MatchDetail>> {
    #[derive(sqlx::FromRow)]
    struct Listed {
        #[sqlx(flatten)]
        row: MatchRow,
        completed_at: Option<i64>,
    }
    let rows: Vec<Listed> = sqlx::query_as(&format!(
        "SELECT {MATCH_COLUMNS}, m.completed_at FROM camp_matches m WHERE m.camp_id = ?"
    ))
    .bind(camp_id)
    .fetch_all(pool)
    .await?;

    let mut matches = Vec::with_capacity(rows.len());
    for m in rows {
        let players = sqlx::query_as::<_, (i64, String, Option<i64>, i64)>(
            "SELECT user_id, side, points_after, is_captain FROM camp_match_players WHERE match_id = ?",
        )
        .bind(&m.row.id)
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|p| MatchPlayerRow {
            user_id: p.0,
            side: p.1,
            points_after: p.2,
            is_captain: p.3 != 0,
        })
        .collect();
        let votes = sqlx::query_as::<_, (i64, String)>(
            "SELECT user_id, choice FROM camp_refresh_votes WHERE match_id = ?",
        )
        .bind(&m.row.id)
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|(user_id, choice)| RefreshVote {
            user_id,
            refresh: choice != "keep",
        })
        .collect();
        matches.push(MatchDetail {
            row: m.row,
            number: None,
            completed_at: m.completed_at,
            players,
            votes,
        });
    }

    let finished = |m: &MatchDetail| m.row.status == "completed" && m.completed_at.is_some();
    let mut order: Vec<(i64, String)> = matches
        .iter()
        .filter(|m| finished(m))
        .map(|m| (m.completed_at.unwrap_or(0), m.row.id.clone()))
        .collect();
    order.sort();
    for m in matches.iter_mut().filter(|m| finished(m)) {
        m.number = order
            .iter()
            .position(|(_, id)| *id == m.row.id)
            .map(|i| i as i64 + 1);
    }
    matches.sort_by(|a, b| match (finished(a), finished(b)) {
        (false, false) => a.row.slot.cmp(&b.row.slot),
        (false, true) => std::cmp::Ordering::Less,
        (true, false) => std::cmp::Ordering::Greater,
        (true, true) => b.number.cmp(&a.number),
    });
    Ok(matches)
}

/// Each slot's newest finished match, with its players and refresh votes, by slot.
pub async fn last_finished_by_slot(pool: &SqlitePool, camp_id: &str) -> Result<Vec<OpenMatch>> {
    let rows: Vec<MatchRow> = sqlx::query_as(&format!(
        "SELECT {MATCH_COLUMNS} FROM camp_matches m
         WHERE m.camp_id = ? AND m.status = 'completed' AND m.completed_at IS NOT NULL
           AND NOT EXISTS (
             SELECT 1 FROM camp_matches n
             WHERE n.camp_id = m.camp_id AND n.slot = m.slot AND n.status = 'completed'
               AND (n.completed_at > m.completed_at OR (n.completed_at = m.completed_at AND n.rowid > m.rowid))
           )
         ORDER BY m.slot"
    ))
    .bind(camp_id)
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let players = sqlx::query_as::<_, (i64, String, Option<i64>, i64)>(
            "SELECT user_id, side, points_after, is_captain FROM camp_match_players WHERE match_id = ?",
        )
        .bind(&row.id)
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|p| MatchPlayerRow {
            user_id: p.0,
            side: p.1,
            points_after: p.2,
            is_captain: p.3 != 0,
        })
        .collect();
        let votes = sqlx::query_as::<_, (i64, String)>(
            "SELECT user_id, choice FROM camp_refresh_votes WHERE match_id = ?",
        )
        .bind(&row.id)
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|(user_id, choice)| RefreshVote {
            user_id,
            refresh: choice != "keep",
        })
        .collect();
        out.push(OpenMatch { row, players, votes });
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlayerStats {
    /// Finished matches only.
    pub played: i64,
    pub wins: i64,
    /// Points added (or, below zero, taken) by hand by admins.
    pub adjusted: i64,
    /// Finished matches where this player was the MVP.
    pub mvps: i64,
}

/// Matches played and won, and manual point changes, per player of a camp.
pub async fn player_stats(pool: &SqlitePool, camp_id: &str) -> Result<HashMap<i64, PlayerStats>> {
    let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT mp.user_id, COUNT(*), SUM(CASE WHEN mp.side = m.winner_side THEN 1 ELSE 0 END)
         FROM camp_match_players mp
         JOIN camp_matches m ON m.id = mp.match_id
         WHERE m.camp_id = ? AND m.status = 'completed'
         GROUP BY mp.user_id",
    )
    .bind(camp_id)
    .fetch_all(pool)
    .await?;
    let mut stats: HashMap<i64, PlayerStats> = rows
        .into_iter()
        .map(|(user_id, played, wins)| (user_id, PlayerStats { played, wins, ..PlayerStats::default() }))
        .collect();
    let adjustments: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT user_id, SUM(delta) FROM camp_point_adjustments WHERE camp_id = ? GROUP BY user_id",
    )
    .bind(camp_id)
    .fetch_all(pool)
    .await?;
    for (user_id, adjusted) in adjustments {
        stats.entry(user_id).or_default().adjusted = adjusted;
    }
    let mvps: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT mvp_user_id, COUNT(*) FROM camp_matches
         WHERE camp_id = ? AND status = 'completed' AND mvp_user_id IS NOT NULL
         GROUP BY mvp_user_id",
    )
    .bind(camp_id)
    .fetch_all(pool)
    .await?;
    for (user_id, count) in mvps {
        stats.entry(user_id).or_default().mvps = count;
    }
    Ok(stats)
}

/// The most points one manual change can add or take.
pub const MAX_POINT_ADJUSTMENT: i64 = 50;

/// Adds `delta` points to a player by hand (negative takes them away), while the camp runs.
/// Returns the player's new total.
pub async fn adjust_points(pool: &SqlitePool, camp_id: &str, user_id: i64, delta: i64) -> Result<i64> {
    if delta == 0 || delta.abs() > MAX_POINT_ADJUSTMENT {
        return Err(anyhow!("o ajuste precisa ser de 1 a {MAX_POINT_ADJUSTMENT} pontos"));
    }
    let mut tx = pool.begin().await?;
    let status: Option<String> = sqlx::query_scalar("SELECT status FROM camps WHERE id = ?")
        .bind(camp_id)
        .fetch_optional(&mut *tx)
        .await?;
    if status.as_deref() != Some("running") {
        return Err(anyhow!("os pontos só podem ser ajustados com o camp em andamento"));
    }
    let points: Option<i64> =
        sqlx::query_scalar("SELECT points FROM camp_players WHERE camp_id = ? AND user_id = ?")
            .bind(camp_id)
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(points) = points else {
        return Err(anyhow!("esse jogador não está no camp"));
    };
    let total = points + delta;
    if total < 0 {
        return Err(anyhow!("o jogador tem {points} pontos; não dá para tirar {}", -delta));
    }
    sqlx::query("UPDATE camp_players SET points = ? WHERE camp_id = ? AND user_id = ?")
        .bind(total)
        .bind(camp_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO camp_point_adjustments (camp_id, user_id, delta, created_at) VALUES (?, ?, ?, ?)")
        .bind(camp_id)
        .bind(user_id)
        .bind(delta)
        .bind(now())
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE camps SET updated_at = ? WHERE id = ?")
        .bind(now())
        .bind(camp_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(total)
}

/// Puts the queue in this order. `user_ids` must be exactly the players queued right now, so a
/// page showing an outdated queue can't drop or duplicate anyone.
pub async fn reorder_queue(pool: &SqlitePool, camp_id: &str, user_ids: &[i64]) -> Result<()> {
    let mut tx = pool.begin().await?;
    let status: Option<String> = sqlx::query_scalar("SELECT status FROM camps WHERE id = ?")
        .bind(camp_id)
        .fetch_optional(&mut *tx)
        .await?;
    if status.as_deref() != Some("running") {
        return Err(anyhow!("a fila só existe com o camp em andamento"));
    }
    let mut queued: Vec<i64> = sqlx::query_scalar(
        "SELECT user_id FROM camp_players WHERE camp_id = ? AND location = 'queued'",
    )
    .bind(camp_id)
    .fetch_all(&mut *tx)
    .await?;
    let mut wanted = user_ids.to_vec();
    queued.sort_unstable();
    wanted.sort_unstable();
    if queued != wanted {
        return Err(anyhow!("a fila mudou enquanto você reordenava; confira e tente de novo"));
    }
    for (position, user_id) in user_ids.iter().enumerate() {
        sqlx::query("UPDATE camp_players SET queue_position = ? WHERE camp_id = ? AND user_id = ?")
            .bind(position as i64)
            .bind(camp_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("UPDATE camps SET updated_at = ? WHERE id = ?")
        .bind(now())
        .bind(camp_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// A server's settings, and whether they were saved on the admin page. A server that never
/// saved any runs on `defaults`, the `.env` values (`GuildSettings::from_config`).
pub async fn guild_settings(
    pool: &SqlitePool,
    guild_id: i64,
    defaults: &GuildSettings,
) -> Result<(GuildSettings, bool)> {
    #[allow(clippy::type_complexity)]
    let row = sqlx::query_as::<
        _,
        (
            Option<i64>,
            Option<i64>,
            Option<i64>,
            Option<i64>,
            Option<i64>,
            i64,
            Option<String>,
            i64,
            i64,
            i64,
            i64,
            String,
            i64,
            Option<i64>,
        ),
    >(
        "SELECT queue_voice_id, match1_hiddenking_voice_id, match1_archmother_voice_id,
                match2_hiddenking_voice_id, match2_archmother_voice_id, create_lobby, server_region,
                draft_timer_seconds, use_draft_tool, draft_reserve_seconds, draft_bans_per_team,
                draft_view, dm_captains, checkin_channel_id
         FROM guild_settings WHERE guild_id = ?",
    )
    .bind(guild_id)
    .fetch_optional(pool)
    .await?;
    let Some(r) = row else {
        return Ok((defaults.clone(), false));
    };
    let id = |v: Option<i64>| v.map(|v| v as u64);
    Ok((
        GuildSettings {
            queue_voice_id: id(r.0),
            match1_hiddenking_voice_id: id(r.1),
            match1_archmother_voice_id: id(r.2),
            match2_hiddenking_voice_id: id(r.3),
            match2_archmother_voice_id: id(r.4),
            create_lobby: r.5 != 0,
            server_region: r.6,
            use_draft_tool: r.8 != 0,
            draft_timer_seconds: r.7 as u32,
            draft_reserve_seconds: r.9 as u32,
            draft_bans_per_team: r.10 as u32,
            draft_view: DraftView::parse(&r.11).unwrap_or(DraftView::Cinematic),
            dm_captains: r.12 != 0,
            checkin_channel_id: id(r.13),
        },
        true,
    ))
}

pub async fn save_guild_settings(pool: &SqlitePool, guild_id: i64, settings: &GuildSettings) -> Result<()> {
    let id = |v: Option<u64>| v.map(|v| v as i64);
    sqlx::query(
        "INSERT INTO guild_settings (guild_id, queue_voice_id, match1_hiddenking_voice_id,
             match1_archmother_voice_id, match2_hiddenking_voice_id, match2_archmother_voice_id,
             create_lobby, server_region, draft_timer_seconds, use_draft_tool, draft_reserve_seconds,
             draft_bans_per_team, draft_view, dm_captains, checkin_channel_id, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(guild_id) DO UPDATE SET
             queue_voice_id = excluded.queue_voice_id,
             match1_hiddenking_voice_id = excluded.match1_hiddenking_voice_id,
             match1_archmother_voice_id = excluded.match1_archmother_voice_id,
             match2_hiddenking_voice_id = excluded.match2_hiddenking_voice_id,
             match2_archmother_voice_id = excluded.match2_archmother_voice_id,
             create_lobby = excluded.create_lobby,
             server_region = excluded.server_region,
             draft_timer_seconds = excluded.draft_timer_seconds,
             use_draft_tool = excluded.use_draft_tool,
             draft_reserve_seconds = excluded.draft_reserve_seconds,
             draft_bans_per_team = excluded.draft_bans_per_team,
             draft_view = excluded.draft_view,
             dm_captains = excluded.dm_captains,
             checkin_channel_id = excluded.checkin_channel_id,
             updated_at = excluded.updated_at",
    )
    .bind(guild_id)
    .bind(id(settings.queue_voice_id))
    .bind(id(settings.match1_hiddenking_voice_id))
    .bind(id(settings.match1_archmother_voice_id))
    .bind(id(settings.match2_hiddenking_voice_id))
    .bind(id(settings.match2_archmother_voice_id))
    .bind(settings.create_lobby)
    .bind(&settings.server_region)
    .bind(settings.draft_timer_seconds as i64)
    .bind(settings.use_draft_tool)
    .bind(settings.draft_reserve_seconds as i64)
    .bind(settings.draft_bans_per_team as i64)
    .bind(settings.draft_view.as_str())
    .bind(settings.dm_captains)
    .bind(id(settings.checkin_channel_id))
    .bind(now())
    .execute(pool)
    .await?;
    Ok(())
}

fn new_overlay_token() -> String {
    let bytes: [u8; 16] = rand::random();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The secret in a server's OBS overlay links, made on first use.
pub async fn overlay_token(pool: &SqlitePool, guild_id: i64) -> Result<String> {
    sqlx::query("INSERT OR IGNORE INTO overlay_links (guild_id, token, created_at) VALUES (?, ?, ?)")
        .bind(guild_id)
        .bind(new_overlay_token())
        .bind(now())
        .execute(pool)
        .await?;
    let token = sqlx::query_scalar("SELECT token FROM overlay_links WHERE guild_id = ?")
        .bind(guild_id)
        .fetch_one(pool)
        .await?;
    Ok(token)
}

/// A new secret for the server's overlay links; the old links stop working.
pub async fn reset_overlay_token(pool: &SqlitePool, guild_id: i64) -> Result<String> {
    let token = new_overlay_token();
    sqlx::query(
        "INSERT INTO overlay_links (guild_id, token, created_at) VALUES (?, ?, ?)
         ON CONFLICT (guild_id) DO UPDATE SET token = excluded.token, created_at = excluded.created_at",
    )
    .bind(guild_id)
    .bind(&token)
    .bind(now())
    .execute(pool)
    .await?;
    Ok(token)
}

/// The server an overlay link's secret belongs to.
pub async fn overlay_guild(pool: &SqlitePool, token: &str) -> Result<Option<i64>> {
    let guild_id = sqlx::query_scalar("SELECT guild_id FROM overlay_links WHERE token = ?")
        .bind(token)
        .fetch_optional(pool)
        .await?;
    Ok(guild_id)
}

/// The server a match belongs to, through its camp.
pub async fn match_guild_id(pool: &SqlitePool, match_id: &str) -> Result<Option<i64>> {
    let guild_id = sqlx::query_scalar(
        "SELECT c.guild_id FROM camp_matches m JOIN camps c ON c.id = m.camp_id WHERE m.id = ?",
    )
    .bind(match_id)
    .fetch_optional(pool)
    .await?;
    Ok(guild_id)
}

#[derive(Clone, Debug)]
pub struct HistoricMatch {
    pub camp_id: String,
    pub row: MatchRow,
    pub players: Vec<MatchPlayerRow>,
}

pub async fn load_match_info(
    pool: &SqlitePool,
    match_id: &str,
    guild_id: i64,
) -> Result<HistoricMatch> {
    #[derive(sqlx::FromRow)]
    struct Found {
        #[sqlx(flatten)]
        row: MatchRow,
        camp_id: String,
        guild_id: i64,
    }
    let found: Found = sqlx::query_as(&format!(
        "SELECT {MATCH_COLUMNS}, m.camp_id, c.guild_id
         FROM camp_matches m
         JOIN camps c ON c.id = m.camp_id
         WHERE m.id = ?"
    ))
    .bind(match_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| anyhow!("partida não encontrada"))?;
    if found.guild_id != guild_id {
        return Err(anyhow!("essa partida pertence a outro servidor"));
    }
    let match_row = found.row;
    let camp_id = found.camp_id;
    let mp = sqlx::query_as::<_, (i64, String, Option<i64>, i64)>(
        "SELECT user_id, side, points_after, is_captain FROM camp_match_players WHERE match_id = ?",
    )
    .bind(match_id)
    .fetch_all(pool)
    .await?;
    let players = mp
        .into_iter()
        .map(|p| MatchPlayerRow {
            user_id: p.0,
            side: p.1,
            points_after: p.2,
            is_captain: p.3 != 0,
        })
        .collect();
    Ok(HistoricMatch {
        camp_id,
        row: match_row,
        players,
    })
}

pub async fn load_restore_camps(pool: &SqlitePool) -> Result<Vec<CampState>> {
    let rows = sqlx::query_as::<_, CampColumns>(&format!(
        "SELECT {CAMP_COLUMNS} FROM camps WHERE status IN ('signup', 'running')"
    ))
    .fetch_all(pool)
    .await?;
    let mut out = Vec::new();
    for row in rows {
        match assemble_state(pool, row).await {
            Ok(state) => out.push(state),
            Err(err) => tracing::error!(error = %err, "skipping inconsistent camp on restore"),
        }
    }
    Ok(out)
}

async fn assemble_state(pool: &SqlitePool, c: CampColumns) -> Result<CampState> {
    let camp = CampRow {
        id: c.0,
        guild_id: c.1,
        channel_id: c.2,
        board_message_id: c.3,
        target_size: c.4,
        match_size: c.5,
        status: c.6,
        match_count: c.7,
        finals: c.8,
        checkin_channel_id: c.9,
        checkin_message_id: c.10,
    };
    #[allow(clippy::type_complexity)]
    let player_rows = sqlx::query_as::<_, (i64, i64, String, Option<i64>, i64, i64, i64, Option<String>, bool, bool)>(&format!(
        "SELECT p.user_id, p.points, p.location, p.queue_position, {MATCHES_PLAYED}, p.is_s_rank, p.is_ss_rank,
                r.role, p.removed_at IS NOT NULL, p.checked_in != 0
         FROM camp_players p
         LEFT JOIN guild_player_roles r ON r.guild_id = ? AND r.user_id = p.user_id
         WHERE p.camp_id = ?
         ORDER BY p.queue_position IS NULL, p.queue_position, p.joined_at, p.user_id"
    ))
    .bind(camp.guild_id)
    .bind(&camp.id)
    .fetch_all(pool)
    .await?;
    let players = player_rows
        .into_iter()
        .map(|p| PlayerRow {
            user_id: p.0,
            points: p.1,
            location: p.2,
            queue_position: p.3,
            matches_played: p.4,
            s_rank: p.5 != 0,
            ss_rank: p.6 != 0,
            role: p.7.as_deref().and_then(Role::parse),
            removed: p.8,
            checked_in: p.9,
        })
        .collect();

    let match_rows: Vec<MatchRow> = sqlx::query_as(&format!(
        "SELECT {MATCH_COLUMNS} FROM camp_matches m
         WHERE m.camp_id = ? AND m.status IN ('voting', 'live') ORDER BY m.slot"
    ))
    .bind(&camp.id)
    .fetch_all(pool)
    .await?;

    let mut open_matches = Vec::new();
    for row in match_rows {
        let mp = sqlx::query_as::<_, (i64, String, Option<i64>, i64)>(
            "SELECT user_id, side, points_after, is_captain FROM camp_match_players WHERE match_id = ?",
        )
        .bind(&row.id)
        .fetch_all(pool)
        .await?;
        let match_players: Vec<MatchPlayerRow> = mp
            .into_iter()
            .map(|p| MatchPlayerRow {
                user_id: p.0,
                side: p.1,
                points_after: p.2,
                is_captain: p.3 != 0,
            })
            .collect();
        let votes: Vec<RefreshVote> = sqlx::query_as::<_, (i64, String)>(
            "SELECT user_id, choice FROM camp_refresh_votes WHERE match_id = ?",
        )
        .bind(&row.id)
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|(user_id, choice)| RefreshVote {
            user_id,
            refresh: choice != "keep",
        })
        .collect();
        let expected = camp.layout().match_size;
        if match_players.len() != expected {
            tracing::error!(
                camp_id = %camp.id,
                match_id = row.id,
                count = match_players.len(),
                expected,
                "inconsistent match roster; skipping restore of this camp"
            );
            return Err(anyhow!(
                "partida inconsistente {}: tem {} jogadores (esperado {})",
                row.id,
                match_players.len(),
                expected
            ));
        }
        open_matches.push(OpenMatch {
            row,
            players: match_players,
            votes,
        });
    }

    Ok(CampState {
        camp,
        players,
        open_matches,
    })
}

/// Puts players on the roster, up to the camp's size, not counting players an admin removed. In
/// signup they wait for the queue to start; while the camp runs they join the end of the queue
/// with no points and no matches, so they're picked ahead of everyone who played more. Returns
/// who was added and who was left out (already on the roster, or no room).
pub async fn add_players(pool: &SqlitePool, camp_id: &str, user_ids: &[i64]) -> Result<(Vec<i64>, Vec<i64>)> {
    let state = load_camp(pool, camp_id)
        .await?
        .ok_or_else(|| anyhow!("camp não encontrado"))?;
    if !matches!(state.camp.status.as_str(), "signup" | "running") {
        return Err(anyhow!("o camp não está ativo"));
    }
    let mut added = Vec::new();
    let mut skipped = Vec::new();
    let mut seen: std::collections::HashSet<i64> =
        state.players.iter().map(|p| p.user_id).collect();
    let mut active = state.active_players().count() as i64;
    let mut position = if state.camp.status == "signup" {
        state.players.len()
    } else {
        state.queued_count()
    } as i64;
    let ts = now();
    let mut tx = pool.begin().await?;
    for user_id in user_ids {
        if !seen.insert(*user_id) || active >= state.camp.target_size {
            skipped.push(*user_id);
            continue;
        }
        sqlx::query(
            "INSERT INTO camp_players (camp_id, user_id, points, location, queue_position, consecutive_matches, joined_at)
             VALUES (?, ?, 0, 'queued', ?, 0, ?)",
        )
        .bind(camp_id)
        .bind(user_id)
        .bind(position)
        .bind(ts)
        .execute(&mut *tx)
        .await?;
        added.push(*user_id);
        active += 1;
        position += 1;
    }
    sqlx::query("UPDATE camps SET updated_at = ? WHERE id = ?")
        .bind(ts)
        .bind(camp_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((added, skipped))
}

/// What taking a player out of a camp did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removal {
    /// Before the queue started: off the roster, as if they never signed up.
    Deleted,
    /// Out of the queue now.
    Removed,
    /// In an open match: they play it out, then stay out of the queue.
    AfterMatch,
}

/// Before the queue starts, takes the player off the roster. While the camp runs, takes them out
/// of the queue and of every new match, the final included, keeping their points and matches; a
/// player in an open match leaves once it ends. `restore_player` brings them back.
pub async fn remove_player(pool: &SqlitePool, camp_id: &str, user_id: i64) -> Result<Removal> {
    let state = load_camp(pool, camp_id)
        .await?
        .ok_or_else(|| anyhow!("camp não encontrado"))?;
    match state.camp.status.as_str() {
        "signup" => {}
        "running" => return remove_from_running_camp(pool, &state, user_id).await,
        _ => return Err(anyhow!("o camp não está em andamento")),
    }
    let mut tx = pool.begin().await?;
    let deleted = sqlx::query("DELETE FROM camp_players WHERE camp_id = ? AND user_id = ?")
        .bind(camp_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if deleted == 0 {
        return Err(anyhow!("esse jogador não está no elenco"));
    }
    reindex_signup_queue(&mut tx, camp_id).await?;
    sqlx::query("UPDATE camps SET updated_at = ? WHERE id = ?")
        .bind(now())
        .bind(camp_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Removal::Deleted)
}

async fn remove_from_running_camp(pool: &SqlitePool, state: &CampState, user_id: i64) -> Result<Removal> {
    let camp_id = state.camp.id.as_str();
    let player = state
        .players
        .iter()
        .find(|p| p.user_id == user_id)
        .ok_or_else(|| anyhow!("esse jogador não está no elenco"))?;
    if player.removed {
        return Err(anyhow!("esse jogador já foi removido do camp"));
    }
    let queued = player.location == "queued";
    let ts = now();
    let mut tx = pool.begin().await?;
    if queued {
        sqlx::query(
            "UPDATE camp_players SET removed_at = ?, location = 'removed', queue_position = NULL
             WHERE camp_id = ? AND user_id = ?",
        )
        .bind(ts)
        .bind(camp_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        reindex_queued(&mut tx, camp_id).await?;
    } else {
        sqlx::query("UPDATE camp_players SET removed_at = ? WHERE camp_id = ? AND user_id = ?")
            .bind(ts)
            .bind(camp_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("UPDATE camps SET updated_at = ? WHERE id = ?")
        .bind(ts)
        .bind(camp_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(if queued { Removal::Removed } else { Removal::AfterMatch })
}

/// Undoes `remove_player` while the camp runs: back at the end of the queue, or, still in their
/// match, back to the queue when it ends like everyone else.
pub async fn restore_player(pool: &SqlitePool, camp_id: &str, user_id: i64) -> Result<()> {
    let state = load_camp(pool, camp_id)
        .await?
        .ok_or_else(|| anyhow!("camp não encontrado"))?;
    if state.camp.status != "running" {
        return Err(anyhow!("o camp não está em andamento"));
    }
    let player = state
        .players
        .iter()
        .find(|p| p.user_id == user_id)
        .ok_or_else(|| anyhow!("esse jogador não está no elenco"))?;
    if !player.removed {
        return Err(anyhow!("esse jogador não foi removido do camp"));
    }
    let ts = now();
    let mut tx = pool.begin().await?;
    if player.location == "removed" {
        sqlx::query(
            "UPDATE camp_players SET removed_at = NULL, location = 'queued', queue_position = ?
             WHERE camp_id = ? AND user_id = ?",
        )
        .bind(state.queued_count() as i64)
        .bind(camp_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    } else {
        sqlx::query("UPDATE camp_players SET removed_at = NULL WHERE camp_id = ? AND user_id = ?")
            .bind(camp_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("UPDATE camps SET updated_at = ? WHERE id = ?")
        .bind(ts)
        .bind(camp_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Players an admin removed while they were in a match leave it for good: no queue place.
async fn set_aside_removed(tx: &mut Transaction<'_, Sqlite>, camp_id: &str, user_ids: &[i64]) -> Result<Vec<i64>> {
    let mut removed = Vec::new();
    for user_id in user_ids {
        let is_removed: bool = sqlx::query_scalar(
            "SELECT removed_at IS NOT NULL FROM camp_players WHERE camp_id = ? AND user_id = ?",
        )
        .bind(camp_id)
        .bind(user_id)
        .fetch_one(&mut **tx)
        .await?;
        if is_removed {
            sqlx::query(
                "UPDATE camp_players SET location = 'removed', queue_position = NULL
                 WHERE camp_id = ? AND user_id = ?",
            )
            .bind(camp_id)
            .bind(user_id)
            .execute(&mut **tx)
            .await?;
            removed.push(*user_id);
        }
    }
    Ok(removed)
}

/// Replace the camp's S-rank list. Returns the selected users who are not on the roster.
pub async fn set_s_rank(pool: &SqlitePool, camp_id: &str, user_ids: &[i64]) -> Result<Vec<i64>> {
    let state = load_camp(pool, camp_id)
        .await?
        .ok_or_else(|| anyhow!("camp não encontrado"))?;
    if !matches!(state.camp.status.as_str(), "signup" | "running") {
        return Err(anyhow!("o camp não está ativo"));
    }
    let not_on_roster: Vec<i64> = user_ids
        .iter()
        .copied()
        .filter(|id| !state.players.iter().any(|p| p.user_id == *id))
        .collect();
    let mut tx = pool.begin().await?;
    for player in &state.players {
        sqlx::query(
            "UPDATE camp_players SET is_s_rank = ?1, is_ss_rank = is_ss_rank AND NOT ?1
             WHERE camp_id = ?2 AND user_id = ?3",
        )
            .bind(user_ids.contains(&player.user_id))
            .bind(camp_id)
            .bind(player.user_id)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("UPDATE camps SET updated_at = ? WHERE id = ?")
        .bind(now())
        .bind(camp_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(not_on_roster)
}

/// Set one player's S-rank flag; S rank takes away SS rank. Works during signup and while running;
/// matches created afterwards use it.
pub async fn set_player_s_rank(pool: &SqlitePool, camp_id: &str, user_id: i64, s_rank: bool) -> Result<()> {
    set_player_rank(pool, camp_id, user_id, s_rank, "is_s_rank", "is_ss_rank").await
}

/// Set one player's SS-rank flag; SS rank takes away S rank. Like `set_player_s_rank`.
pub async fn set_player_ss_rank(pool: &SqlitePool, camp_id: &str, user_id: i64, ss_rank: bool) -> Result<()> {
    set_player_rank(pool, camp_id, user_id, ss_rank, "is_ss_rank", "is_s_rank").await
}

/// Sets the `column` flag, and clears `other` when it's set: a player is S rank, SS rank or neither.
async fn set_player_rank(
    pool: &SqlitePool,
    camp_id: &str,
    user_id: i64,
    on: bool,
    column: &'static str,
    other: &'static str,
) -> Result<()> {
    let updated = sqlx::query(&format!(
        "UPDATE camp_players SET {column} = ?1, {other} = {other} AND NOT ?1
         WHERE camp_id = ?2 AND user_id = ?3
           AND camp_id IN (SELECT id FROM camps WHERE status IN ('signup', 'running'))"
    ))
    .bind(on)
    .bind(camp_id)
    .bind(user_id)
    .execute(pool)
    .await?
    .rows_affected();
    if updated == 0 {
        return Err(anyhow!("esse jogador não está no elenco de um camp ativo"));
    }
    Ok(())
}

/// Sets a roster player's main role, or clears it with `None`. The role belongs to the camp's
/// server, so the player keeps it in later camps there. Matches split afterwards use it.
pub async fn set_player_role(pool: &SqlitePool, camp_id: &str, user_id: i64, role: Option<Role>) -> Result<()> {
    let guild_id: Option<i64> = sqlx::query_scalar(
        "SELECT c.guild_id FROM camps c JOIN camp_players p ON p.camp_id = c.id
         WHERE c.id = ? AND p.user_id = ? AND c.status IN ('signup', 'running')",
    )
    .bind(camp_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    let Some(guild_id) = guild_id else {
        return Err(anyhow!("esse jogador não está no elenco de um camp ativo"));
    };
    match role {
        Some(role) => {
            sqlx::query(
                "INSERT INTO guild_player_roles (guild_id, user_id, role) VALUES (?, ?, ?)
                 ON CONFLICT (guild_id, user_id) DO UPDATE SET role = excluded.role",
            )
            .bind(guild_id)
            .bind(user_id)
            .bind(role.as_str())
            .execute(pool)
            .await?;
        }
        None => {
            sqlx::query("DELETE FROM guild_player_roles WHERE guild_id = ? AND user_id = ?")
                .bind(guild_id)
                .bind(user_id)
                .execute(pool)
                .await?;
        }
    }
    Ok(())
}

async fn reindex_signup_queue(tx: &mut Transaction<'_, Sqlite>, camp_id: &str) -> Result<()> {
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT user_id FROM camp_players WHERE camp_id = ? ORDER BY joined_at, user_id",
    )
    .bind(camp_id)
    .fetch_all(&mut **tx)
    .await?;
    for (i, user_id) in ids.into_iter().enumerate() {
        sqlx::query("UPDATE camp_players SET queue_position = ? WHERE camp_id = ? AND user_id = ?")
            .bind(i as i64)
            .bind(camp_id)
            .bind(user_id)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

async fn write_queue_order(
    tx: &mut Transaction<'_, Sqlite>,
    camp_id: &str,
    ordered: &[QueuePlayer],
) -> Result<()> {
    for player in ordered {
        sqlx::query(
            "UPDATE camp_players SET location = 'queued', queue_position = ?
             WHERE camp_id = ? AND user_id = ?",
        )
        .bind(player.queue_position)
        .bind(camp_id)
        .bind(player.user_id)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// Where a match's players are, by its slot.
fn slot_location(slot: i64) -> &'static str {
    if slot == 1 {
        "match_1"
    } else {
        "match_2"
    }
}

/// The slots a match can take, one per stream.
pub const SLOTS: [i64; 2] = [1, 2];

/// `wanted` if it's free (an error if not), else the first free slot; `None` when both are taken.
async fn free_slot(tx: &mut Transaction<'_, Sqlite>, camp_id: &str, wanted: Option<i64>) -> Result<Option<i64>> {
    let used: Vec<i64> = sqlx::query_scalar(
        "SELECT slot FROM camp_matches WHERE camp_id = ? AND status IN ('voting', 'live')",
    )
    .bind(camp_id)
    .fetch_all(&mut **tx)
    .await?;
    if let Some(slot) = wanted {
        if !SLOTS.contains(&slot) {
            return Err(anyhow!("a vaga da partida precisa ser 1 ou 2"));
        }
        if used.contains(&slot) {
            return Err(anyhow!("a vaga {slot} já tem uma partida aberta"));
        }
        return Ok(Some(slot));
    }
    Ok(SLOTS.into_iter().find(|slot| !used.contains(slot)))
}

async fn camp_layout_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    camp_id: &str,
) -> Result<CampLayout> {
    let match_size: i64 = sqlx::query_scalar("SELECT match_size FROM camps WHERE id = ?")
        .bind(camp_id)
        .fetch_one(&mut **tx)
        .await?;
    Ok(CampLayout::from_match_size(match_size))
}

async fn insert_match_players(
    tx: &mut Transaction<'_, Sqlite>,
    match_id: &str,
    split: &TeamSplit,
) -> Result<()> {
    for (side, team, captains) in [
        ("hiddenking", &split.hiddenking, &split.hiddenking_captains),
        ("archmother", &split.archmother, &split.archmother_captains),
    ] {
        for user_id in team {
            sqlx::query(
                "INSERT INTO camp_match_players (match_id, user_id, side, is_captain) VALUES (?, ?, ?, ?)",
            )
            .bind(match_id)
            .bind(user_id)
            .bind(side)
            .bind(captains.contains(user_id))
            .execute(&mut **tx)
            .await?;
        }
    }
    Ok(())
}

async fn pull_match_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    camp_id: &str,
    points: MatchPoints,
    slot: Option<i64>,
) -> Result<Option<String>> {
    let slot = match free_slot(tx, camp_id, slot).await? {
        Some(s) => s,
        None => return Ok(None),
    };
    let layout = camp_layout_in_tx(tx, camp_id).await?;
    // Everyone queued, and whether the match can take them (check-in).
    let queued: Vec<(Candidate, bool)> = sqlx::query_as::<_, (i64, i64, i64, i64, Option<String>, i64, bool)>(&format!(
        "SELECT {}, {PICKABLE} {PLAYERS_WITH_ROLES}
         WHERE p.camp_id = ? AND p.location = 'queued'
         ORDER BY p.queue_position",
        seat_columns()
    ))
    .bind(camp_id)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .map(|r| (candidate((r.0, r.1, r.2, r.3, r.4, r.5)), r.6))
    .collect();
    let pickable: Vec<Candidate> = queued.iter().filter(|(_, ok)| *ok).map(|(c, _)| *c).collect();
    if pickable.len() < layout.match_size {
        return Ok(None);
    }
    let seats = queue::pick_match_seats(&pickable, layout.match_size);
    let split = queue::split_match(&seats, false, &mut rand::thread_rng());
    let match_id = generate_unique_match_id(tx).await?;
    let queue_before = queue_snapshot(queued.iter().map(|(c, _)| c.seat.user_id));

    sqlx::query(
        "INSERT INTO camp_matches (id, camp_id, slot, status, refresh_used, is_final, win_points, loss_points, queue_before)
         VALUES (?, ?, ?, 'voting', 0, 0, ?, ?, ?)",
    )
    .bind(&match_id)
    .bind(camp_id)
    .bind(slot)
    .bind(points.win)
    .bind(points.loss)
    .bind(&queue_before)
    .execute(&mut **tx)
    .await?;
    insert_match_players(tx, &match_id, &split).await?;

    let location = slot_location(slot);
    for user_id in split.hiddenking.iter().chain(&split.archmother) {
        sqlx::query(
            "UPDATE camp_players SET location = ?, queue_position = NULL WHERE camp_id = ? AND user_id = ?",
        )
        .bind(location)
        .bind(camp_id)
        .bind(user_id)
        .execute(&mut **tx)
        .await?;
    }

    let remaining: Vec<i64> = sqlx::query_scalar(
        "SELECT user_id FROM camp_players WHERE camp_id = ? AND location = 'queued' ORDER BY queue_position",
    )
    .bind(camp_id)
    .fetch_all(&mut **tx)
    .await?;
    for (i, user_id) in remaining.into_iter().enumerate() {
        sqlx::query("UPDATE camp_players SET queue_position = ? WHERE camp_id = ? AND user_id = ?")
            .bind(i as i64)
            .bind(camp_id)
            .bind(user_id)
            .execute(&mut **tx)
            .await?;
    }
    Ok(Some(match_id))
}

/// Shuffles the roster into the queue and starts the camp. It takes enough players for one match;
/// the rest can join later (`add_players`).
pub async fn start_queue(pool: &SqlitePool, camp_id: &str) -> Result<Vec<i64>> {
    let state = load_camp(pool, camp_id)
        .await?
        .ok_or_else(|| anyhow!("camp não encontrado"))?;
    if state.camp.status != "signup" {
        return Err(anyhow!("a fila já foi iniciada"));
    }
    let need = state.camp.layout().match_size;
    if state.players.len() < need {
        return Err(anyhow!(
            "precisa de pelo menos {need} jogadores para a primeira partida, tem {}",
            state.players.len()
        ));
    }

    let mut tx = pool.begin().await?;
    let roster: Vec<Seat> = sqlx::query_as::<_, SeatColumns>(&format!(
        "SELECT {} {PLAYERS_WITH_ROLES}
         WHERE p.camp_id = ? ORDER BY p.joined_at, p.user_id",
        seat_columns()
    ))
    .bind(camp_id)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|columns| candidate(columns).seat)
    .collect();
    let original: Vec<i64> = roster.iter().map(|p| p.user_id).collect();
    let team_size = state.camp.layout().match_size / 2;
    let mut rng = StdRng::from_entropy();
    let mut ids = queue::starting_queue(&roster, team_size, &mut rng);
    // Shuffle again if it happened to keep the signup order.
    for _ in 0..16 {
        if ids != original || ids.len() < 2 {
            break;
        }
        ids = queue::starting_queue(&roster, team_size, &mut rng);
    }
    for (i, user_id) in ids.iter().enumerate() {
        sqlx::query(
            "UPDATE camp_players SET queue_position = ?, location = 'queued'
             WHERE camp_id = ? AND user_id = ?",
        )
        .bind(i as i64)
        .bind(camp_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("UPDATE camps SET status = 'running', updated_at = ? WHERE id = ? AND status = 'signup'")
        .bind(now())
        .bind(camp_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(ids)
}

/// A match from the front of the queue, or in the finals from the top of the ranking, giving
/// `points` to its players when it ends, in the first free slot.
pub async fn create_match(
    pool: &SqlitePool,
    camp_id: &str,
    guild_id: i64,
    points: MatchPoints,
) -> Result<(String, String)> {
    create_match_in_slot(pool, camp_id, guild_id, points, None).await
}

/// Like `create_match`, in `slot` (1 or 2, each one stream) when given; refused if it's taken.
pub async fn create_match_in_slot(
    pool: &SqlitePool,
    camp_id: &str,
    guild_id: i64,
    points: MatchPoints,
    slot: Option<i64>,
) -> Result<(String, String)> {
    let points = points.check()?;
    let mut state = load_camp(pool, camp_id)
        .await?
        .ok_or_else(|| anyhow!("camp não encontrado"))?;
    if state.camp.guild_id != guild_id || state.camp.status != "running" {
        state = load_active_for_guild(pool, guild_id)
            .await?
            .ok_or_else(|| anyhow!("inicie a fila primeiro (clique em **Iniciar fila** no elenco)"))?;
    }
    if state.camp.status == "signup" {
        start_queue(pool, &state.camp.id).await?;
        state = load_camp(pool, &state.camp.id)
            .await?
            .ok_or_else(|| anyhow!("camp não encontrado após iniciar a fila"))?;
    }
    if state.camp.status != "running" {
        let status = match state.camp.status.as_str() {
            "signup" => "em inscrição",
            "ended" => "encerrado",
            "cancelled_signup" => "inscrição cancelada",
            "cancelled_running" => "cancelado em andamento",
            other => other,
        };
        return Err(anyhow!(
            "o camp `{}` está {}, não em andamento. Clique em **Iniciar fila** no elenco primeiro.",
            state.camp.id,
            status
        ));
    }
    let camp_id = state.camp.id.clone();
    if state.camp.finals {
        let match_id = create_finals_match(pool, &state, points, slot).await?;
        return Ok((camp_id, match_id));
    }
    if state.open_matches.len() >= 2 {
        return Err(anyhow!("as duas vagas de partida já estão ocupadas"));
    }
    let need = state.camp.layout().match_size;
    let queued = state.pickable_queued_count();
    if queued < need {
        if state.camp.checkin() {
            return Err(anyhow!(
                "precisa de {need} jogadores na fila que clicaram em **Entrar na fila** para criar uma partida, tem {queued}"
            ));
        }
        return Err(anyhow!(
            "precisa de {need} jogadores na fila para criar uma partida, tem {queued}"
        ));
    }
    let mut tx = pool.begin().await?;
    let match_id = pull_match_in_tx(&mut tx, &camp_id, points, slot)
        .await?
        .ok_or_else(|| anyhow!("não foi possível criar uma partida a partir da fila"))?;
    tx.commit().await?;
    Ok((camp_id, match_id))
}

/// What pressing Entrar na fila or Sair da fila did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckIn {
    Changed,
    /// They were already in (or out).
    Unchanged,
    /// Not on the camp's roster.
    NotOnRoster,
    /// An admin took them out of the camp.
    Removed,
    /// The camp has no check-in, or isn't in signup or running.
    Closed,
}

/// Puts a player in (`checked_in`) or out of the check-in: out, matches don't take them, though
/// they keep their place in the queue, their points and an open match they're in.
pub async fn set_checked_in(pool: &SqlitePool, camp_id: &str, user_id: i64, checked_in: bool) -> Result<CheckIn> {
    let state = load_camp(pool, camp_id)
        .await?
        .ok_or_else(|| anyhow!("camp não encontrado"))?;
    if !state.camp.checkin() || !matches!(state.camp.status.as_str(), "signup" | "running") {
        return Ok(CheckIn::Closed);
    }
    let Some(player) = state.players.iter().find(|p| p.user_id == user_id) else {
        return Ok(CheckIn::NotOnRoster);
    };
    if player.removed {
        return Ok(CheckIn::Removed);
    }
    if player.checked_in == checked_in {
        return Ok(CheckIn::Unchanged);
    }
    sqlx::query("UPDATE camp_players SET checked_in = ? WHERE camp_id = ? AND user_id = ?")
        .bind(checked_in)
        .bind(camp_id)
        .bind(user_id)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE camps SET updated_at = ? WHERE id = ?")
        .bind(now())
        .bind(camp_id)
        .execute(pool)
        .await?;
    Ok(CheckIn::Changed)
}

/// Turns on the camp's check-in, its message in `channel_id` (posted next, `set_checkin_message`).
/// Turning it on, only the players of open matches start in: everyone else presses Entrar na fila.
/// Already on (posting the message again), everyone stays as they are.
pub async fn start_checkin(pool: &SqlitePool, camp_id: &str, channel_id: i64) -> Result<()> {
    let state = load_camp(pool, camp_id)
        .await?
        .ok_or_else(|| anyhow!("camp não encontrado"))?;
    if !matches!(state.camp.status.as_str(), "signup" | "running") {
        return Err(anyhow!("o camp não está ativo"));
    }
    let mut tx = pool.begin().await?;
    if !state.camp.checkin() {
        sqlx::query(
            "UPDATE camp_players SET checked_in = (location IN ('match_1', 'match_2') AND removed_at IS NULL)
             WHERE camp_id = ?",
        )
        .bind(camp_id)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("UPDATE camps SET checkin_channel_id = ?, checkin_message_id = NULL, updated_at = ? WHERE id = ?")
        .bind(channel_id)
        .bind(now())
        .bind(camp_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn set_checkin_message(pool: &SqlitePool, camp_id: &str, message_id: i64) -> Result<()> {
    sqlx::query("UPDATE camps SET checkin_message_id = ? WHERE id = ?")
        .bind(message_id)
        .bind(camp_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Turns the camp's check-in off: matches take whoever is queued again.
pub async fn stop_checkin(pool: &SqlitePool, camp_id: &str) -> Result<()> {
    sqlx::query(
        "UPDATE camps SET checkin_channel_id = NULL, checkin_message_id = NULL, updated_at = ? WHERE id = ?",
    )
    .bind(now())
    .bind(camp_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// From now on every new match is played by the top of the ranking (`next_finalists`). Needs a
/// scored match first.
pub async fn enter_finals(pool: &SqlitePool, camp_id: &str) -> Result<()> {
    let state = load_camp(pool, camp_id)
        .await?
        .ok_or_else(|| anyhow!("camp não encontrado"))?;
    if !state.can_enter_finals() {
        if state.camp.status != "running" {
            return Err(anyhow!("o camp não está em andamento"));
        }
        if state.camp.finals {
            return Err(anyhow!("o camp já está na final"));
        }
        if state.camp.match_count < 1 {
            return Err(anyhow!("jogue pelo menos uma partida pontuada antes da final"));
        }
        return Err(anyhow!(
            "a final precisa de {} jogadores no camp",
            state.camp.layout().match_size
        ));
    }
    set_finals(pool, camp_id, true).await
}

/// Back to matches from the queue, e.g. after entering the finals by mistake. Not while a finals
/// match is open; the finals matches already played stay finals matches.
pub async fn leave_finals(pool: &SqlitePool, camp_id: &str) -> Result<()> {
    let state = load_camp(pool, camp_id)
        .await?
        .ok_or_else(|| anyhow!("camp não encontrado"))?;
    if !state.can_leave_finals() {
        if state.camp.status != "running" {
            return Err(anyhow!("o camp não está em andamento"));
        }
        if !state.camp.finals {
            return Err(anyhow!("o camp não está na final"));
        }
        return Err(anyhow!("termine ou cancele a partida da final antes de sair da final"));
    }
    set_finals(pool, camp_id, false).await
}

async fn set_finals(pool: &SqlitePool, camp_id: &str, finals: bool) -> Result<()> {
    sqlx::query("UPDATE camps SET finals = ?, updated_at = ? WHERE id = ? AND status = 'running'")
        .bind(finals)
        .bind(now())
        .bind(camp_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Who the next match would take: the front of the queue, or in the finals the top of the ranking.
pub async fn up_next(pool: &SqlitePool, state: &CampState) -> Result<Vec<i64>> {
    if state.camp.finals {
        return next_finalists(pool, state).await;
    }
    let mut queued: Vec<&PlayerRow> = state
        .players
        .iter()
        .filter(|p| p.location == "queued" && state.pickable(p))
        .collect();
    queued.sort_by_key(|p| p.queue_position.unwrap_or(i64::MAX));
    let candidates: Vec<Candidate> = queued.into_iter().map(PlayerRow::candidate).collect();
    Ok(queue::pick_match_seats(&candidates, state.camp.layout().match_size)
        .iter()
        .map(|s| s.user_id)
        .collect())
}

/// Who plays the next finals match: the top of the ranking, as many as a match takes, out of
/// everyone an admin didn't remove and, with check-in, who is in (see `queue::select_finalists`).
pub async fn next_finalists(pool: &SqlitePool, state: &CampState) -> Result<Vec<i64>> {
    let stats = player_stats(pool, &state.camp.id).await?;
    let last_final: Vec<i64> = sqlx::query_scalar(
        "SELECT user_id FROM camp_match_players WHERE match_id = (
             SELECT id FROM camp_matches WHERE camp_id = ? AND is_final != 0 AND status = 'completed'
             ORDER BY completed_at DESC, rowid DESC LIMIT 1
         )",
    )
    .bind(&state.camp.id)
    .fetch_all(pool)
    .await?;
    let candidates: Vec<queue::Finalist> = state
        .active_players()
        .filter(|p| state.pickable(p))
        .map(|p| queue::Finalist {
            user_id: p.user_id,
            points: p.points,
            matches_played: p.matches_played,
            mvps: stats.get(&p.user_id).map_or(0, |s| s.mvps),
            wins: stats.get(&p.user_id).map_or(0, |s| s.wins),
            played_last_final: last_final.contains(&p.user_id),
            queue_position: p.queue_position,
        })
        .collect();
    Ok(queue::select_finalists(&candidates, state.camp.layout().match_size))
}

/// A finals match: the top of the ranking (`next_finalists`), with teams balanced by points. Only
/// with no other match open, so every finalist is free to play.
async fn create_finals_match(
    pool: &SqlitePool,
    state: &CampState,
    points: MatchPoints,
    slot: Option<i64>,
) -> Result<String> {
    if !state.open_matches.is_empty() {
        return Err(anyhow!("termine as partidas abertas antes da próxima partida da final"));
    }
    let camp_id = state.camp.id.as_str();
    let need = state.camp.layout().match_size;
    let batch = next_finalists(pool, state).await?;
    if batch.len() < need {
        return Err(anyhow!(
            "precisa de {need} jogadores na final, tem {}",
            batch.len()
        ));
    }

    let seats: Vec<Seat> = batch
        .iter()
        .filter_map(|user_id| state.players.iter().find(|p| p.user_id == *user_id))
        .map(PlayerRow::seat)
        .collect();
    let split = queue::split_match(&seats, true, &mut StdRng::from_entropy());

    let mut tx = pool.begin().await?;
    let slot = free_slot(&mut tx, camp_id, slot)
        .await?
        .ok_or_else(|| anyhow!("não há vaga livre para partida"))?;

    let match_id = generate_unique_match_id(&mut tx).await?;
    // `players` is in queue order.
    let queue_before = queue_snapshot(
        state
            .players
            .iter()
            .filter(|p| p.location == "queued")
            .map(|p| p.user_id),
    );

    sqlx::query(
        "INSERT INTO camp_matches (id, camp_id, slot, status, refresh_used, is_final, win_points, loss_points, queue_before)
         VALUES (?, ?, ?, 'voting', 0, 1, ?, ?, ?)",
    )
    .bind(&match_id)
    .bind(camp_id)
    .bind(slot)
    .bind(points.win)
    .bind(points.loss)
    .bind(&queue_before)
    .execute(&mut *tx)
    .await?;
    insert_match_players(&mut tx, &match_id, &split).await?;

    let location = slot_location(slot);
    for user_id in split.hiddenking.iter().chain(&split.archmother) {
        sqlx::query(
            "UPDATE camp_players SET location = ?, queue_position = NULL WHERE camp_id = ? AND user_id = ?",
        )
        .bind(location)
        .bind(camp_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    }

    let remaining: Vec<i64> = sqlx::query_scalar(
        "SELECT user_id FROM camp_players WHERE camp_id = ? AND location = 'queued' ORDER BY queue_position",
    )
    .bind(camp_id)
    .fetch_all(&mut *tx)
    .await?;
    for (i, user_id) in remaining.into_iter().enumerate() {
        sqlx::query("UPDATE camp_players SET queue_position = ? WHERE camp_id = ? AND user_id = ?")
            .bind(i as i64)
            .bind(camp_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(match_id)
}

#[derive(Debug)]
pub enum RefreshOutcome {
    Recorded {
        /// Refresh votes so far, from either team.
        refresh: usize,
        keep: usize,
        voted: usize,
        total: usize,
        needed: usize,
    },
    AlreadyUsed,
    NotInMatch,
    AlreadyVoted,
    Refreshed(RefreshChange),
    Kept { voted: usize, total: usize },
}

pub async fn vote_refresh_choice(
    pool: &SqlitePool,
    match_id: &str,
    user_id: i64,
    want_refresh: bool,
) -> Result<RefreshOutcome> {
    let mut tx = pool.begin().await?;
    let match_row = sqlx::query_as::<_, (String, i64, String, i64)>(
        "SELECT status, refresh_used, camp_id, is_final FROM camp_matches WHERE id = ?",
    )
    .bind(match_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| anyhow!("partida não encontrada"))?;
    if match_row.0 != "voting" {
        return Err(anyhow!("atualizar os times só é possível antes de iniciar o lobby"));
    }
    if match_row.1 != 0 {
        return Ok(RefreshOutcome::AlreadyUsed);
    }
    let layout = camp_layout_in_tx(&mut tx, &match_row.2).await?;
    let needed = layout.refresh_votes;
    let side: Option<String> =
        sqlx::query_scalar("SELECT side FROM camp_match_players WHERE match_id = ? AND user_id = ?")
            .bind(match_id)
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
    if side.is_none() {
        return Ok(RefreshOutcome::NotInMatch);
    }
    let already: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM camp_refresh_votes WHERE match_id = ? AND user_id = ?")
            .bind(match_id)
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
    if already.is_some() {
        return Ok(RefreshOutcome::AlreadyVoted);
    }
    sqlx::query("INSERT INTO camp_refresh_votes (match_id, user_id, choice) VALUES (?, ?, ?)")
        .bind(match_id)
        .bind(user_id)
        .bind(if want_refresh { "refresh" } else { "keep" })
        .execute(&mut *tx)
        .await?;

    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM camp_match_players WHERE match_id = ?")
        .bind(match_id)
        .fetch_one(&mut *tx)
        .await?;
    let choices: Vec<String> = sqlx::query_scalar("SELECT choice FROM camp_refresh_votes WHERE match_id = ?")
        .bind(match_id)
        .fetch_all(&mut *tx)
        .await?;
    let total = total as usize;
    let voted = choices.len();
    let keep = choices.iter().filter(|c| *c == "keep").count();
    let refresh = voted - keep;

    if refresh >= needed {
        let change = resort_teams(&mut tx, &match_row.2, match_id, match_row.3 != 0).await?;
        tx.commit().await?;
        return Ok(RefreshOutcome::Refreshed(change));
    }

    let refresh_impossible = refresh + (total - voted) < needed;
    if refresh_impossible || voted == total {
        sqlx::query("UPDATE camp_matches SET refresh_used = 1 WHERE id = ?")
            .bind(match_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(RefreshOutcome::Kept { voted, total });
    }

    tx.commit().await?;
    Ok(RefreshOutcome::Recorded {
        refresh,
        keep,
        voted,
        total,
        needed,
    })
}

/// Who a refresh brought in from the queue, and who it sent back there.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RefreshChange {
    pub joined: Vec<i64>,
    pub left: Vec<i64>,
}

/// The refresh itself: new teams (S rank apart, new captains), the match's refresh used up and
/// its votes cleared. A normal match also draws from the queue (`queue::refresh_roster`), and
/// whoever loses their seat goes back to the queue, which stays in order of matches played. The
/// finals keep their players.
async fn resort_teams(
    tx: &mut Transaction<'_, Sqlite>,
    camp_id: &str,
    match_id: &str,
    is_final: bool,
) -> Result<RefreshChange> {
    let slot: i64 = sqlx::query_scalar("SELECT slot FROM camp_matches WHERE id = ?")
        .bind(match_id)
        .fetch_one(&mut **tx)
        .await?;
    let roster: Vec<i64> = sqlx::query_scalar("SELECT user_id FROM camp_match_players WHERE match_id = ?")
        .bind(match_id)
        .fetch_all(&mut **tx)
        .await?;
    #[allow(clippy::type_complexity)]
    let players: Vec<(String, Candidate, bool)> =
        sqlx::query_as::<_, (String, i64, i64, i64, i64, Option<String>, i64, bool)>(&format!(
            "SELECT p.location, {}, {PICKABLE} {PLAYERS_WITH_ROLES} WHERE p.camp_id = ? ORDER BY p.queue_position",
            seat_columns()
        ))
        .bind(camp_id)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(|p| (p.0, candidate((p.1, p.2, p.3, p.4, p.5, p.6)), p.7))
        .collect();
    let playing: Vec<Candidate> = roster
        .iter()
        .map(|id| {
            players.iter().map(|p| p.1).find(|c| c.seat.user_id == *id).unwrap_or(Candidate {
                seat: Seat { user_id: *id, points: 0, s_rank: false, ss_rank: false, role: None },
                matches_played: 0,
            })
        })
        .collect();
    let queued: Vec<Candidate> = players
        .iter()
        .filter(|p| p.0 == "queued")
        .map(|p| p.1)
        .collect();
    // With check-in, only players who are in can come in from the queue.
    let pickable: Vec<Candidate> = players
        .iter()
        .filter(|p| p.0 == "queued" && p.2)
        .map(|p| p.1)
        .collect();
    let (seats, split) = {
        let mut rng = rand::thread_rng();
        let seats: Vec<Seat> = if is_final {
            playing.iter().map(|c| c.seat).collect()
        } else {
            queue::refresh_roster(&playing, &pickable, &mut rng)
        };
        let split = queue::split_match(&seats, is_final, &mut rng);
        (seats, split)
    };
    let change = RefreshChange {
        joined: seats
            .iter()
            .map(|s| s.user_id)
            .filter(|id| !roster.contains(id))
            .collect(),
        left: roster
            .iter()
            .copied()
            .filter(|id| !seats.iter().any(|s| s.user_id == *id))
            .collect(),
    };

    sqlx::query("DELETE FROM camp_match_players WHERE match_id = ?")
        .bind(match_id)
        .execute(&mut **tx)
        .await?;
    insert_match_players(tx, match_id, &split).await?;
    for user_id in &change.joined {
        sqlx::query(
            "UPDATE camp_players SET location = ?, queue_position = NULL WHERE camp_id = ? AND user_id = ?",
        )
        .bind(slot_location(slot))
        .bind(camp_id)
        .bind(user_id)
        .execute(&mut **tx)
        .await?;
    }
    if !change.left.is_empty() {
        let removed = set_aside_removed(tx, camp_id, &change.left).await?;
        let back = playing
            .iter()
            .filter(|c| change.left.contains(&c.seat.user_id) && !removed.contains(&c.seat.user_id));
        let waiting = queued.iter().filter(|c| !change.joined.contains(&c.seat.user_id));
        // Those who lost their seat first among equals: they were already in a match.
        let mut line: Vec<&Candidate> = back.chain(waiting).collect();
        line.sort_by_key(|c| c.matches_played);
        for (i, user_id) in line.into_iter().map(|c| c.seat.user_id).enumerate() {
            sqlx::query(
                "UPDATE camp_players SET location = 'queued', queue_position = ? WHERE camp_id = ? AND user_id = ?",
            )
            .bind(i as i64)
            .bind(camp_id)
            .bind(user_id)
            .execute(&mut **tx)
            .await?;
        }
    }
    sqlx::query("UPDATE camp_matches SET refresh_used = 1 WHERE id = ?")
        .bind(match_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM camp_refresh_votes WHERE match_id = ?")
        .bind(match_id)
        .execute(&mut **tx)
        .await?;
    Ok(change)
}

/// An admin ends a match's refresh vote early by re-sorting the teams, as if the refresh had
/// passed. Votes cast so far are dropped; the draft can start right after.
pub async fn refresh_by_admin(pool: &SqlitePool, camp_id: &str, match_id: &str) -> Result<RefreshChange> {
    let mut tx = pool.begin().await?;
    let is_final: Option<i64> = sqlx::query_scalar(
        "SELECT is_final FROM camp_matches
         WHERE id = ? AND camp_id = ? AND status = 'voting' AND refresh_used = 0",
    )
    .bind(match_id)
    .bind(camp_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(is_final) = is_final else {
        return Err(anyhow!("a votação desta partida não está aberta"));
    };
    let change = resort_teams(&mut tx, camp_id, match_id, is_final != 0).await?;
    sqlx::query("UPDATE camp_matches SET refreshed_by_admin = 1 WHERE id = ?")
        .bind(match_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(change)
}

/// An admin ends a match's refresh vote early and keeps the teams, e.g. when someone can't vote.
/// Votes already cast stay; the draft can start right after.
pub async fn close_voting(pool: &SqlitePool, camp_id: &str, match_id: &str) -> Result<()> {
    let updated = sqlx::query(
        "UPDATE camp_matches SET refresh_used = 1, vote_closed_by_admin = 1
         WHERE id = ? AND camp_id = ? AND status = 'voting' AND refresh_used = 0",
    )
    .bind(match_id)
    .bind(camp_id)
    .execute(pool)
    .await?
    .rows_affected();
    if updated == 0 {
        return Err(anyhow!("a votação desta partida já terminou"));
    }
    Ok(())
}

pub async fn start_live_match(
    pool: &SqlitePool,
    match_id: &str,
    party_id: Option<String>,
    party_code: Option<String>,
) -> Result<()> {
    let updated = sqlx::query(
        "UPDATE camp_matches SET status = 'live', party_id = ?, party_code = ? WHERE id = ? AND status = 'voting'",
    )
    .bind(party_id)
    .bind(party_code)
    .bind(match_id)
    .execute(pool)
    .await?
    .rows_affected();
    if updated == 0 {
        return Err(anyhow!("essa partida não está esperando para começar"));
    }
    Ok(())
}

/// Ends a live match. `mvp_user_id`, one of its players, breaks ties in the final ranking.
pub async fn report_winner(
    pool: &SqlitePool,
    camp_id: &str,
    match_id: &str,
    winner_side: &str,
    mvp_user_id: Option<i64>,
) -> Result<()> {
    let mut tx = pool.begin().await?;
    let found: Option<(String, i64, i64)> = sqlx::query_as(
        "SELECT status, win_points, loss_points FROM camp_matches WHERE id = ? AND camp_id = ?",
    )
    .bind(match_id)
    .bind(camp_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(("live", win, loss)) = found.as_ref().map(|(s, w, l)| (s.as_str(), *w, *l)) else {
        return Err(anyhow!("essa partida não está ao vivo"));
    };
    let match_points = MatchPoints { win, loss };

    let roster: Vec<(i64, String)> =
        sqlx::query_as("SELECT user_id, side FROM camp_match_players WHERE match_id = ?")
            .bind(match_id)
            .fetch_all(&mut *tx)
            .await?;
    let layout = camp_layout_in_tx(&mut tx, camp_id).await?;
    if roster.len() != layout.match_size {
        return Err(anyhow!("elenco da partida inconsistente"));
    }
    if let Some(mvp) = mvp_user_id {
        if !roster.iter().any(|(user_id, side)| *user_id == mvp && side == winner_side) {
            return Err(anyhow!("o MVP precisa ser um jogador do time vencedor"));
        }
    }

    let waiters_raw: Vec<i64> = sqlx::query_scalar(
        "SELECT user_id FROM camp_players
         WHERE camp_id = ? AND location = 'queued' ORDER BY queue_position",
    )
    .bind(camp_id)
    .fetch_all(&mut *tx)
    .await?;

    let mut finished = Vec::new();
    for (user_id, side) in &roster {
        let won = side == winner_side;
        sqlx::query("UPDATE camp_players SET points = points + ? WHERE camp_id = ? AND user_id = ?")
            .bind(match_points.for_side(won))
            .bind(camp_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        let points: i64 =
            sqlx::query_scalar("SELECT points FROM camp_players WHERE camp_id = ? AND user_id = ?")
                .bind(camp_id)
                .bind(user_id)
                .fetch_one(&mut *tx)
                .await?;
        sqlx::query("UPDATE camp_match_players SET points_after = ? WHERE match_id = ? AND user_id = ?")
            .bind(points)
            .bind(match_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        finished.push(QueuePlayer {
            user_id: *user_id,
            matches_played: 0,
            queue_position: 0,
            just_won: Some(won),
        });
    }

    let ts = now();
    sqlx::query(
        "UPDATE camp_matches SET status = 'completed', winner_side = ?, completed_at = ?, mvp_user_id = ?
         WHERE id = ?",
    )
    .bind(winner_side)
    .bind(ts)
    .bind(mvp_user_id)
    .bind(match_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE camps SET match_count = match_count + 1, updated_at = ? WHERE id = ?")
        .bind(ts)
        .bind(camp_id)
        .execute(&mut *tx)
        .await?;
    crate::stats::queue_in_tx(&mut tx, match_id).await?;

    // With this match counted.
    let played = matches_played_in_tx(&mut tx, camp_id).await?;
    let matches_of = |user_id: i64| played.get(&user_id).copied().unwrap_or(0);
    for player in &mut finished {
        player.matches_played = matches_of(player.user_id);
    }
    let waiters: Vec<QueuePlayer> = waiters_raw
        .into_iter()
        .enumerate()
        .map(|(i, user_id)| QueuePlayer {
            user_id,
            matches_played: matches_of(user_id),
            queue_position: i as i64,
            just_won: None,
        })
        .collect();

    let roster_ids: Vec<i64> = roster.iter().map(|(id, _)| *id).collect();
    let removed = set_aside_removed(&mut tx, camp_id, &roster_ids).await?;
    finished.retain(|p| !removed.contains(&p.user_id));
    let ordered = queue::requeue(waiters, finished, &mut rand::thread_rng());
    write_queue_order(&mut tx, camp_id, &ordered).await?;

    tx.commit().await?;
    Ok(())
}

struct CorrectableMatch {
    slot: i64,
    is_final: bool,
    winner_side: String,
    party_code: Option<String>,
    points: MatchPoints,
    roster: Vec<(i64, String)>,
}

fn other_side(side: &str) -> Result<&'static str> {
    match side {
        "hiddenking" => Ok("archmother"),
        "archmother" => Ok("hiddenking"),
        _ => Err(anyhow!("vencedor inválido")),
    }
}

async fn require_correctable_match(
    tx: &mut Transaction<'_, Sqlite>,
    camp_id: &str,
    match_id: &str,
    require_free_slot: bool,
) -> Result<CorrectableMatch> {
    let camp_status: Option<String> = sqlx::query_scalar("SELECT status FROM camps WHERE id = ?")
        .bind(camp_id)
        .fetch_optional(&mut **tx)
        .await?;
    match camp_status.as_deref() {
        Some("running") => {}
        Some(_) => return Err(anyhow!("o camp não está em andamento")),
        None => return Err(anyhow!("camp não encontrado")),
    }

    #[allow(clippy::type_complexity)]
    let row: Option<(String, i64, Option<String>, Option<i64>, i64, Option<String>, i64, i64)> =
        sqlx::query_as(
            "SELECT status, slot, winner_side, completed_at, is_final, party_code, win_points, loss_points
             FROM camp_matches WHERE id = ? AND camp_id = ?",
        )
        .bind(match_id)
        .bind(camp_id)
        .fetch_optional(&mut **tx)
        .await?;
    let Some((status, slot, winner_side, _completed_at, is_final, party_code, win, loss)) = row else {
        return Err(anyhow!("partida não encontrada"));
    };
    let Some(winner_side) = winner_side else {
        return Err(anyhow!("não é mais possível corrigir esta partida"));
    };
    if status != "completed" {
        return Err(anyhow!("não é mais possível corrigir esta partida"));
    }

    let latest: Option<String> = sqlx::query_scalar(
        "SELECT id FROM camp_matches
         WHERE camp_id = ? AND status = 'completed' AND completed_at IS NOT NULL
         ORDER BY completed_at DESC, id DESC LIMIT 1",
    )
    .bind(camp_id)
    .fetch_optional(&mut **tx)
    .await?;
    if latest.as_deref() != Some(match_id) {
        return Err(anyhow!("não é mais possível corrigir esta partida"));
    }

    let roster: Vec<(i64, String)> =
        sqlx::query_as("SELECT user_id, side FROM camp_match_players WHERE match_id = ?")
            .bind(match_id)
            .fetch_all(&mut **tx)
            .await?;
    if roster.is_empty() {
        return Err(anyhow!("elenco da partida inconsistente"));
    }
    for (user_id, _) in &roster {
        let location: Option<String> = sqlx::query_scalar(
            "SELECT location FROM camp_players WHERE camp_id = ? AND user_id = ?",
        )
        .bind(camp_id)
        .bind(user_id)
        .fetch_optional(&mut **tx)
        .await?;
        if !matches!(location.as_deref(), Some("queued" | "removed")) {
            return Err(anyhow!(
                "não é mais possível corrigir esta partida (os jogadores já foram para outra partida)"
            ));
        }
    }

    if require_free_slot {
        let occupied: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM camp_matches
             WHERE camp_id = ? AND slot = ? AND status IN ('voting', 'live') LIMIT 1",
        )
        .bind(camp_id)
        .bind(slot)
        .fetch_optional(&mut **tx)
        .await?;
        if occupied.is_some() {
            return Err(anyhow!(
                "não é mais possível reabrir esta partida (o slot já está em uso)"
            ));
        }
    }

    Ok(CorrectableMatch {
        slot,
        is_final: is_final != 0,
        winner_side,
        party_code,
        points: MatchPoints { win, loss },
        roster,
    })
}

async fn reindex_queued(tx: &mut Transaction<'_, Sqlite>, camp_id: &str) -> Result<()> {
    let rows: Vec<i64> = sqlx::query_scalar(
        "SELECT user_id FROM camp_players
         WHERE camp_id = ? AND location = 'queued' ORDER BY queue_position",
    )
    .bind(camp_id)
    .fetch_all(&mut **tx)
    .await?;
    let ordered: Vec<QueuePlayer> = rows
        .into_iter()
        .enumerate()
        .map(|(i, user_id)| QueuePlayer {
            user_id,
            matches_played: 0,
            queue_position: i as i64,
            just_won: None,
        })
        .collect();
    write_queue_order(tx, camp_id, &ordered).await
}

pub struct CompletedMatchView {
    pub is_final: bool,
    pub winner_side: String,
    pub party_code: Option<String>,
}

/// Changes the MVP of the camp's latest result while the camp runs. Unlike the winner it moves no
/// points or queue places, so its players may already be in another match.
pub async fn change_mvp(
    pool: &SqlitePool,
    camp_id: &str,
    match_id: &str,
    mvp_user_id: i64,
) -> Result<CompletedMatchView> {
    let mut tx = pool.begin().await?;
    let camp_status: Option<String> = sqlx::query_scalar("SELECT status FROM camps WHERE id = ?")
        .bind(camp_id)
        .fetch_optional(&mut *tx)
        .await?;
    if camp_status.as_deref() != Some("running") {
        return Err(anyhow!("o MVP só pode ser trocado com o camp em andamento"));
    }
    let latest: Option<(String, String, i64, Option<String>)> = sqlx::query_as(
        "SELECT id, winner_side, is_final, party_code FROM camp_matches
         WHERE camp_id = ? AND status = 'completed' AND completed_at IS NOT NULL AND winner_side IS NOT NULL
         ORDER BY completed_at DESC, id DESC LIMIT 1",
    )
    .bind(camp_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((_, winner_side, is_final, party_code)) = latest.filter(|l| l.0 == match_id) else {
        return Err(anyhow!("só dá para trocar o MVP da última partida"));
    };
    let won: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM camp_match_players WHERE match_id = ? AND user_id = ? AND side = ?",
    )
    .bind(match_id)
    .bind(mvp_user_id)
    .bind(&winner_side)
    .fetch_optional(&mut *tx)
    .await?;
    if won.is_none() {
        return Err(anyhow!("o MVP precisa ser um jogador do time vencedor"));
    }
    sqlx::query("UPDATE camp_matches SET mvp_user_id = ? WHERE id = ?")
        .bind(mvp_user_id)
        .bind(match_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE camps SET updated_at = ? WHERE id = ?")
        .bind(now())
        .bind(camp_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(CompletedMatchView {
        is_final: is_final != 0,
        winner_side,
        party_code,
    })
}

/// Moves a player's points when a result is corrected or reopened. Refuses instead of stopping at
/// zero: a points adjustment made after the match would otherwise be lost or turned into points.
async fn add_match_points(tx: &mut Transaction<'_, Sqlite>, camp_id: &str, user_id: i64, delta: i64) -> Result<()> {
    let changed = sqlx::query(
        "UPDATE camp_players SET points = points + ? WHERE camp_id = ? AND user_id = ? AND points + ? >= 0",
    )
    .bind(delta)
    .bind(camp_id)
    .bind(user_id)
    .bind(delta)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if changed == 0 {
        return Err(anyhow!(
            "um jogador desta partida ficaria com pontos negativos, por um ajuste de pontos feito depois dela; devolva esses pontos em Ajustar pontos antes de corrigir"
        ));
    }
    Ok(())
}

pub async fn correct_winner(
    pool: &SqlitePool,
    camp_id: &str,
    match_id: &str,
) -> Result<CompletedMatchView> {
    let mut tx = pool.begin().await?;
    let current = require_correctable_match(&mut tx, camp_id, match_id, false).await?;
    let new_side = other_side(&current.winner_side)?;
    let old_side = current.winner_side.clone();

    for (user_id, side) in &current.roster {
        // What the old result gave is taken back, and the new result's points given.
        let won_before = side == &old_side;
        let delta = current.points.for_side(!won_before) - current.points.for_side(won_before);
        add_match_points(&mut tx, camp_id, *user_id, delta).await?;
        let points: i64 =
            sqlx::query_scalar("SELECT points FROM camp_players WHERE camp_id = ? AND user_id = ?")
                .bind(camp_id)
                .bind(user_id)
                .fetch_one(&mut *tx)
                .await?;
        sqlx::query("UPDATE camp_match_players SET points_after = ? WHERE match_id = ? AND user_id = ?")
            .bind(points)
            .bind(match_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
    }

    // The MVP was on the side that now lost: an admin picks one of the new winners.
    sqlx::query("UPDATE camp_matches SET winner_side = ?, mvp_user_id = NULL WHERE id = ?")
        .bind(new_side)
        .bind(match_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE camps SET updated_at = ? WHERE id = ?")
        .bind(now())
        .bind(camp_id)
        .execute(&mut *tx)
        .await?;

    let roster_ids: Vec<i64> = current.roster.iter().map(|(id, _)| *id).collect();
    let played = matches_played_in_tx(&mut tx, camp_id).await?;
    let matches_of = |user_id: i64| played.get(&user_id).copied().unwrap_or(0);
    let waiters_raw: Vec<i64> = sqlx::query_scalar(
        "SELECT user_id FROM camp_players
         WHERE camp_id = ? AND location = 'queued' ORDER BY queue_position",
    )
    .bind(camp_id)
    .fetch_all(&mut *tx)
    .await?;
    let waiters: Vec<QueuePlayer> = waiters_raw
        .into_iter()
        .filter(|user_id| !roster_ids.contains(user_id))
        .enumerate()
        .map(|(i, user_id)| QueuePlayer {
            user_id,
            matches_played: matches_of(user_id),
            queue_position: i as i64,
            just_won: None,
        })
        .collect();

    let finished: Vec<QueuePlayer> = current
        .roster
        .iter()
        .map(|(user_id, side)| QueuePlayer {
            user_id: *user_id,
            matches_played: matches_of(*user_id),
            queue_position: 0,
            just_won: Some(side == new_side),
        })
        .collect();
    let removed = set_aside_removed(&mut tx, camp_id, &roster_ids).await?;
    let finished = finished.into_iter().filter(|p| !removed.contains(&p.user_id)).collect();

    let ordered = queue::requeue(waiters, finished, &mut rand::thread_rng());
    write_queue_order(&mut tx, camp_id, &ordered).await?;
    tx.commit().await?;
    Ok(CompletedMatchView {
        is_final: current.is_final,
        winner_side: new_side.to_string(),
        party_code: current.party_code,
    })
}

pub async fn reopen_match(pool: &SqlitePool, camp_id: &str, match_id: &str) -> Result<()> {
    let mut tx = pool.begin().await?;
    let current = require_correctable_match(&mut tx, camp_id, match_id, true).await?;
    let location = slot_location(current.slot);

    for (user_id, side) in &current.roster {
        add_match_points(&mut tx, camp_id, *user_id, -current.points.for_side(side == &current.winner_side)).await?;
        sqlx::query(
            "UPDATE camp_players SET location = ?, queue_position = NULL
             WHERE camp_id = ? AND user_id = ?",
        )
        .bind(location)
        .bind(camp_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    }

    sqlx::query(
        "UPDATE camp_matches SET status = 'live', winner_side = NULL, completed_at = NULL, mvp_user_id = NULL
         WHERE id = ?",
    )
    .bind(match_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE camps SET match_count = MAX(0, match_count - 1), updated_at = ? WHERE id = ?",
    )
    .bind(now())
    .bind(camp_id)
    .execute(&mut *tx)
    .await?;

    reindex_queued(&mut tx, camp_id).await?;
    tx.commit().await?;
    Ok(())
}

/// `camp_matches.queue_before`: user IDs in queue order.
fn queue_snapshot(ids: impl Iterator<Item = i64>) -> String {
    ids.map(|id| id.to_string()).collect::<Vec<_>>().join(",")
}

/// The queue once a match is cancelled: whoever was in it when the match was made (`before`) and
/// is back or still waiting, in that order, then anyone else, the match's players first. Without
/// a snapshot (matches from before it was kept), the match's players go to the front.
fn restored_queue(before: Option<&str>, returning: &[i64], waiting: &[i64]) -> Vec<i64> {
    let here = |id: &i64| returning.contains(id) || waiting.contains(id);
    let mut order: Vec<i64> = before
        .unwrap_or_default()
        .split(',')
        .filter_map(|id| id.parse().ok())
        .filter(here)
        .collect();
    for id in returning.iter().chain(waiting) {
        if !order.contains(id) {
            order.push(*id);
        }
    }
    order
}

/// Cancels an open match as if it was never created: its players go back to the queue where they
/// were before it, refreshes included, and the match is deleted. Players an admin removed stay
/// out.
pub async fn cancel_match(pool: &SqlitePool, camp_id: &str, match_id: &str) -> Result<()> {
    let mut tx = pool.begin().await?;
    let camp_status: Option<String> = sqlx::query_scalar("SELECT status FROM camps WHERE id = ?")
        .bind(camp_id)
        .fetch_optional(&mut *tx)
        .await?;
    match camp_status.as_deref() {
        Some("running") => {}
        Some(_) => return Err(anyhow!("o camp não está em andamento")),
        None => return Err(anyhow!("camp não encontrado")),
    }
    let found: Option<(String, Option<String>)> =
        sqlx::query_as("SELECT status, queue_before FROM camp_matches WHERE id = ? AND camp_id = ?")
            .bind(match_id)
            .bind(camp_id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some((status, queue_before)) = found else {
        return Err(anyhow!("partida não encontrada"));
    };
    if status != "voting" && status != "live" {
        return Err(anyhow!("só partidas em andamento podem ser canceladas"));
    }

    let roster: Vec<i64> = sqlx::query_scalar("SELECT user_id FROM camp_match_players WHERE match_id = ?")
        .bind(match_id)
        .fetch_all(&mut *tx)
        .await?;
    let removed = set_aside_removed(&mut tx, camp_id, &roster).await?;
    let returning: Vec<i64> = roster.into_iter().filter(|id| !removed.contains(id)).collect();
    let waiting: Vec<i64> = sqlx::query_scalar(
        "SELECT user_id FROM camp_players WHERE camp_id = ? AND location = 'queued' ORDER BY queue_position",
    )
    .bind(camp_id)
    .fetch_all(&mut *tx)
    .await?;
    for (i, user_id) in restored_queue(queue_before.as_deref(), &returning, &waiting)
        .into_iter()
        .enumerate()
    {
        sqlx::query(
            "UPDATE camp_players SET location = 'queued', queue_position = ? WHERE camp_id = ? AND user_id = ?",
        )
        .bind(i as i64)
        .bind(camp_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    }

    for table in ["camp_refresh_votes", "match_stats", "camp_match_players"] {
        sqlx::query(&format!("DELETE FROM {table} WHERE match_id = ?"))
            .bind(match_id)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("DELETE FROM camp_matches WHERE id = ?")
        .bind(match_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE camps SET updated_at = ? WHERE id = ?")
        .bind(now())
        .bind(camp_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn other_completed_message_ids(
    pool: &SqlitePool,
    camp_id: &str,
    except_match_id: &str,
) -> Result<Vec<i64>> {
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT message_id FROM camp_matches
         WHERE camp_id = ? AND status = 'completed' AND id != ? AND message_id IS NOT NULL",
    )
    .bind(camp_id)
    .bind(except_match_id)
    .fetch_all(pool)
    .await?;
    Ok(ids)
}

pub async fn cancel_camp(pool: &SqlitePool, camp_id: &str) -> Result<()> {
    let state = load_camp(pool, camp_id)
        .await?
        .ok_or_else(|| anyhow!("camp não encontrado"))?;
    let status = if state.camp.status == "signup" {
        "cancelled_signup"
    } else {
        "cancelled_running"
    };
    sqlx::query("UPDATE camps SET status = ?, updated_at = ? WHERE id = ? AND status IN ('signup', 'running')")
        .bind(status)
        .bind(now())
        .bind(camp_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn resume_camp(pool: &SqlitePool, camp_id: &str, guild_id: i64) -> Result<CampState> {
    if load_active_for_guild(pool, guild_id).await?.is_some() {
        return Err(anyhow!("este servidor já tem um camp ativo"));
    }
    let state = load_camp(pool, camp_id)
        .await?
        .ok_or_else(|| anyhow!("camp não encontrado"))?;
    if state.camp.guild_id != guild_id {
        return Err(anyhow!("esse camp pertence a outro servidor"));
    }
    if !matches!(
        state.camp.status.as_str(),
        "cancelled" | "cancelled_signup" | "cancelled_running"
    ) {
        return Err(anyhow!("só um camp cancelado pode ser retomado"));
    }
    let restored = match state.camp.status.as_str() {
        "cancelled_signup" => "signup",
        "cancelled_running" => "running",
        _ if state.open_matches.is_empty() && state.camp.match_count == 0 => "signup",
        _ => "running",
    };
    sqlx::query("UPDATE camps SET status = ?, updated_at = ? WHERE id = ?")
        .bind(restored)
        .bind(now())
        .bind(camp_id)
        .execute(pool)
        .await?;
    load_camp(pool, camp_id)
        .await?
        .ok_or_else(|| anyhow!("o camp desapareceu"))
}

pub async fn end_camp(pool: &SqlitePool, camp_id: &str) -> Result<Vec<PlayerRow>> {
    let state = load_camp(pool, camp_id)
        .await?
        .ok_or_else(|| anyhow!("camp não encontrado"))?;
    if state.camp.status != "running" {
        return Err(anyhow!("o camp não está em andamento"));
    }
    if state.camp.match_count < 1 {
        return Err(anyhow!("encerre o camp depois de pelo menos uma partida pontuada"));
    }
    if !state.open_matches.is_empty() {
        return Err(anyhow!("termine as partidas abertas antes de encerrar o camp"));
    }
    sqlx::query("UPDATE camps SET status = 'ended', updated_at = ? WHERE id = ?")
        .bind(now())
        .bind(camp_id)
        .execute(pool)
        .await?;
    Ok(state.players)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use sqlx::sqlite::SqlitePoolOptions;

    use super::*;

    async fn memory_db() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        migrate(&pool).await.unwrap();
        pool
    }

    /// A 2v2 test camp with its first match open for voting.
    async fn camp_with_match(pool: &SqlitePool) -> (String, String) {
        let camp = create_camp(pool, 1, 10, 4, 4).await.unwrap();
        add_players(pool, &camp.id, &[1, 2, 3, 4]).await.unwrap();
        start_queue(pool, &camp.id).await.unwrap();
        let (_, match_id) = create_match(pool, &camp.id, 1, MatchPoints::default()).await.unwrap();
        (camp.id, match_id)
    }

    fn location(state: &CampState, user_id: i64) -> &str {
        &state.players.iter().find(|p| p.user_id == user_id).unwrap().location
    }

    #[tokio::test]
    async fn with_checkin_matches_only_take_players_who_are_in() {
        let pool = memory_db().await;
        // A 1v1 test camp: two players a match.
        let camp = create_camp(&pool, 1, 10, 4, 2).await.unwrap();
        add_players(&pool, &camp.id, &[1, 2, 3, 4]).await.unwrap();
        start_queue(&pool, &camp.id).await.unwrap();
        assert!(load_camp(&pool, &camp.id).await.unwrap().unwrap().can_create_match());

        // Turned on with no match open, nobody is in yet.
        start_checkin(&pool, &camp.id, 55).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert!(state.camp.checkin() && state.players.iter().all(|p| !p.checked_in));
        assert!(!state.can_create_match());
        assert!(up_next(&pool, &state).await.unwrap().is_empty());
        let refused = create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap_err();
        assert!(refused.to_string().contains("Entrar na fila"), "{refused}");

        // Wherever they are in the queue, the match takes the two who are in.
        assert_eq!(set_checked_in(&pool, &camp.id, 4, true).await.unwrap(), CheckIn::Changed);
        assert_eq!(set_checked_in(&pool, &camp.id, 2, true).await.unwrap(), CheckIn::Changed);
        assert_eq!(set_checked_in(&pool, &camp.id, 2, true).await.unwrap(), CheckIn::Unchanged);
        assert_eq!(set_checked_in(&pool, &camp.id, 99, true).await.unwrap(), CheckIn::NotOnRoster);
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        let mut next = up_next(&pool, &state).await.unwrap();
        next.sort();
        assert_eq!(next, [2, 4]);
        create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        let mut playing: Vec<i64> = state.open_matches[0].players.iter().map(|p| p.user_id).collect();
        playing.sort();
        assert_eq!(playing, [2, 4]);
        assert_eq!(state.queued_count(), 2, "the others keep their place in the queue");
        assert!(!state.can_create_match(), "nobody else is in");

        // Out while playing: they finish the match, and the next ones don't take them.
        assert_eq!(set_checked_in(&pool, &camp.id, 2, false).await.unwrap(), CheckIn::Changed);
        assert_eq!(location(&load_camp(&pool, &camp.id).await.unwrap().unwrap(), 2), "match_1");

        // Posting the message again keeps everyone as they are.
        start_checkin(&pool, &camp.id, 56).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        let checked: Vec<i64> = state.players.iter().filter(|p| p.checked_in).map(|p| p.user_id).collect();
        assert_eq!((state.camp.checkin_channel_id, checked), (Some(56), vec![4]));

        // Off, matches take whoever is queued again.
        stop_checkin(&pool, &camp.id).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert!(!state.camp.checkin() && state.can_create_match());
        assert_eq!(set_checked_in(&pool, &camp.id, 1, true).await.unwrap(), CheckIn::Closed);

        // Turned on again mid-match, the players of the open match start in, nobody else.
        start_checkin(&pool, &camp.id, 55).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        let mut checked: Vec<i64> = state.players.iter().filter(|p| p.checked_in).map(|p| p.user_id).collect();
        checked.sort();
        assert_eq!(checked, [2, 4]);
    }

    #[tokio::test]
    async fn with_checkin_a_refresh_only_brings_in_players_who_are_in() {
        let pool = memory_db().await;
        let camp = create_camp(&pool, 1, 10, 24, 12).await.unwrap();
        let roster: Vec<i64> = (1..=24).collect();
        add_players(&pool, &camp.id, &roster).await.unwrap();
        start_queue(&pool, &camp.id).await.unwrap();
        start_checkin(&pool, &camp.id, 55).await.unwrap();
        // Exactly a match's worth is in.
        for user_id in 1..=12 {
            set_checked_in(&pool, &camp.id, user_id, true).await.unwrap();
        }
        let (_, match_id) = create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap();
        let change = refresh_by_admin(&pool, &camp.id, &match_id).await.unwrap();
        assert!(change.joined.is_empty() && change.left.is_empty(), "{change:?}");

        // Finals take the top of the ranking out of who is in.
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        let finalists = next_finalists(&pool, &state).await.unwrap();
        assert!(finalists.iter().all(|id| (1..=12).contains(id)), "{finalists:?}");
    }

    fn sides(state: &CampState) -> HashMap<i64, String> {
        state.open_matches[0]
            .players
            .iter()
            .map(|p| (p.user_id, p.side.clone()))
            .collect()
    }

    #[tokio::test]
    async fn starting_the_queue_spreads_s_rank_over_the_teams() {
        let pool = memory_db().await;
        let camp = create_camp(&pool, 1, 10, 30, 12).await.unwrap();
        let roster: Vec<i64> = (1..=30).collect();
        add_players(&pool, &camp.id, &roster).await.unwrap();
        let s_rank: Vec<i64> = (1..=8).collect();
        set_s_rank(&pool, &camp.id, &s_rank).await.unwrap();

        let order = start_queue(&pool, &camp.id).await.unwrap();

        let per_team: Vec<usize> = order
            .chunks(6)
            .map(|team| team.iter().filter(|id| s_rank.contains(id)).count())
            .collect();
        assert_eq!(per_team.len(), 5);
        assert!(per_team.iter().all(|n| (1..=2).contains(n)), "{per_team:?}");
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        let mut queued = state.players.clone();
        queued.sort_by_key(|p| p.queue_position);
        assert_eq!(queued.iter().map(|p| p.user_id).collect::<Vec<_>>(), order, "saved in that order");
    }

    #[tokio::test]
    async fn every_ss_rank_player_in_a_match_is_captain() {
        let pool = memory_db().await;
        let camp = create_camp(&pool, 1, 10, 4, 4).await.unwrap();
        add_players(&pool, &camp.id, &[1, 2, 3, 4]).await.unwrap();
        set_s_rank(&pool, &camp.id, &[1, 2, 3, 4]).await.unwrap();
        for user_id in [1, 2, 3] {
            set_player_ss_rank(&pool, &camp.id, user_id, true).await.unwrap();
        }
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        let ranks: Vec<(bool, bool)> = state.players.iter().map(|p| (p.s_rank, p.ss_rank)).collect();
        assert_eq!(ranks.iter().filter(|r| **r == (false, true)).count(), 3, "SS rank takes away S rank");
        start_queue(&pool, &camp.id).await.unwrap();
        create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap();

        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        let players = &state.open_matches[0].players;
        let mut captains: Vec<i64> = players.iter().filter(|p| p.is_captain).map(|p| p.user_id).collect();
        captains.sort();
        assert_eq!(captains, [1, 2, 3], "three SS rank in one 2v2: all captains, one team has two");
        let side_of = |id: i64| players.iter().find(|p| p.user_id == id).unwrap().side.clone();
        let regular_side = side_of(4);
        assert_eq!([1, 2, 3].iter().filter(|id| side_of(**id) == regular_side).count(), 1);
    }

    #[tokio::test]
    async fn six_refresh_votes_from_either_team_refresh_a_6v6() {
        let pool = memory_db().await;
        let camp = create_camp(&pool, 1, 10, 24, 12).await.unwrap();
        add_players(&pool, &camp.id, &(1..=24).collect::<Vec<_>>()).await.unwrap();
        start_queue(&pool, &camp.id).await.unwrap();
        let (_, first) = create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap();
        let (_, second) = create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        let roster = |match_id: &str| -> Vec<(i64, String)> {
            let open = state.open_matches.iter().find(|m| m.row.id == match_id).unwrap();
            open.players.iter().map(|p| (p.user_id, p.side.clone())).collect()
        };

        // Five from one side and one from the other: the sixth vote passes it.
        let players = roster(&first);
        let hk: Vec<i64> = players.iter().filter(|p| p.1 == "hiddenking").map(|p| p.0).collect();
        let am: Vec<i64> = players.iter().filter(|p| p.1 == "archmother").map(|p| p.0).collect();
        for (i, user_id) in hk[..5].iter().enumerate() {
            let outcome = vote_refresh_choice(&pool, &first, *user_id, true).await.unwrap();
            assert!(matches!(outcome, RefreshOutcome::Recorded { refresh, needed: 6, .. } if refresh == i + 1), "{outcome:?}");
        }
        let outcome = vote_refresh_choice(&pool, &first, am[0], true).await.unwrap();
        assert!(matches!(outcome, RefreshOutcome::Refreshed(_)), "{outcome:?}");

        // Seven keeps leave five votes at most: the teams stay.
        let players = roster(&second);
        for (i, (user_id, _)) in players[..7].iter().enumerate() {
            let outcome = vote_refresh_choice(&pool, &second, *user_id, false).await.unwrap();
            if i < 6 {
                assert!(matches!(outcome, RefreshOutcome::Recorded { keep, .. } if keep == i + 1), "{outcome:?}");
            } else {
                assert!(matches!(outcome, RefreshOutcome::Kept { voted: 7, total: 12 }), "{outcome:?}");
            }
        }
    }

    #[tokio::test]
    async fn admin_closes_an_open_vote_and_keeps_the_teams() {
        let pool = memory_db().await;
        let (camp_id, match_id) = camp_with_match(&pool).await;
        vote_refresh_choice(&pool, &match_id, 1, true).await.unwrap();
        let before = load_camp(&pool, &camp_id).await.unwrap().unwrap();

        close_voting(&pool, &camp_id, &match_id).await.unwrap();

        let after = load_camp(&pool, &camp_id).await.unwrap().unwrap();
        let open = &after.open_matches[0];
        assert!(open.row.refresh_used);
        assert!(open.row.vote_closed_by_admin);
        assert_eq!(open.votes.len(), 1, "votes already cast stay");
        assert_eq!(sides(&before), sides(&after), "teams are kept");

        // The vote is over for players too, it can't be closed twice, and the draft can start.
        assert!(matches!(
            vote_refresh_choice(&pool, &match_id, 2, true).await.unwrap(),
            RefreshOutcome::AlreadyUsed
        ));
        assert!(close_voting(&pool, &camp_id, &match_id).await.is_err());
        let draft = CreatedDraft {
            spectator_url: "https://draft.example/x".to_string(),
            join_url: "https://draft.example/x?key=k".to_string(),
        };
        set_draft(&pool, &match_id, &draft).await.unwrap();
    }

    #[tokio::test]
    async fn closing_needs_an_open_vote_in_that_camp() {
        let pool = memory_db().await;
        let (camp_id, match_id) = camp_with_match(&pool).await;
        let other = create_camp(&pool, 2, 20, 24, 12).await.unwrap();

        assert!(close_voting(&pool, &other.id, &match_id).await.is_err());

        close_voting(&pool, &camp_id, &match_id).await.unwrap();
        start_live_match(&pool, &match_id, None, None).await.unwrap();
        assert!(close_voting(&pool, &camp_id, &match_id).await.is_err());
        let state = load_camp(&pool, &camp_id).await.unwrap().unwrap();
        assert_eq!(state.open_matches[0].row.status, "live");
    }

    fn queue_order(state: &CampState) -> Vec<i64> {
        let mut queued: Vec<&PlayerRow> = state
            .players
            .iter()
            .filter(|p| p.location == "queued")
            .collect();
        queued.sort_by_key(|p| p.queue_position);
        queued.iter().map(|p| p.user_id).collect()
    }

    #[tokio::test]
    async fn reorder_takes_exactly_the_queued_players() {
        let pool = memory_db().await;
        // A 1v1 camp of 4: two play, two wait.
        let camp = create_camp(&pool, 1, 10, 4, 2).await.unwrap();
        add_players(&pool, &camp.id, &[1, 2, 3, 4]).await.unwrap();
        start_queue(&pool, &camp.id).await.unwrap();
        create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        let before = queue_order(&state);
        assert_eq!(before.len(), 2);

        let reversed: Vec<i64> = before.iter().rev().copied().collect();
        reorder_queue(&pool, &camp.id, &reversed).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert_eq!(queue_order(&state), reversed);

        assert!(reorder_queue(&pool, &camp.id, &[before[0]]).await.is_err(), "someone left out");
        assert!(reorder_queue(&pool, &camp.id, &[before[0], before[0]]).await.is_err(), "duplicate");
        let playing = state.players.iter().find(|p| p.location != "queued").unwrap().user_id;
        assert!(reorder_queue(&pool, &camp.id, &[before[0], playing]).await.is_err(), "not queued");
    }

    #[tokio::test]
    async fn match_list_and_stats_count_finished_matches() {
        let pool = memory_db().await;
        let (camp_id, first) = camp_with_match(&pool).await;
        close_voting(&pool, &camp_id, &first).await.unwrap();
        start_live_match(&pool, &first, None, None).await.unwrap();
        report_winner(&pool, &camp_id, &first, "hiddenking", None).await.unwrap();
        let (_, second) = create_match(&pool, &camp_id, 1, MatchPoints::default()).await.unwrap();

        let matches = list_matches(&pool, &camp_id).await.unwrap();
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].row.id, second, "open matches come first");
        assert_eq!(matches[0].number, None);
        assert_eq!(matches[1].row.id, first);
        assert_eq!(matches[1].number, Some(1));
        assert_eq!(matches[1].players.len(), 4);

        let stats = player_stats(&pool, &camp_id).await.unwrap();
        let winners: Vec<i64> = matches[1]
            .players
            .iter()
            .filter(|p| p.side == "hiddenking")
            .map(|p| p.user_id)
            .collect();
        for p in &matches[1].players {
            let wins = i64::from(winners.contains(&p.user_id));
            assert_eq!(stats[&p.user_id], PlayerStats { played: 1, wins, ..PlayerStats::default() });
        }
    }

    #[tokio::test]
    async fn matches_give_the_points_they_were_created_with() {
        let pool = memory_db().await;
        let camp = create_camp(&pool, 1, 10, 4, 4).await.unwrap();
        add_players(&pool, &camp.id, &[1, 2, 3, 4]).await.unwrap();
        start_queue(&pool, &camp.id).await.unwrap();
        assert_eq!(last_match_points(&pool, &camp.id).await.unwrap(), MatchPoints::default());
        for bad in [MatchPoints { win: MAX_MATCH_POINTS + 1, loss: 0 }, MatchPoints { win: 1, loss: -1 }] {
            assert!(create_match(&pool, &camp.id, 1, bad).await.is_err());
        }

        let worth = MatchPoints { win: 3, loss: 1 };
        let (_, id) = create_match(&pool, &camp.id, 1, worth).await.unwrap();
        assert_eq!(last_match_points(&pool, &camp.id).await.unwrap(), worth);
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert_eq!(state.open_matches[0].row.points(), worth);
        let sides = sides(&state);
        let points_of = |state: &CampState, side: &str| -> Vec<i64> {
            state.players.iter().filter(|p| sides[&p.user_id] == side).map(|p| p.points).collect()
        };
        close_voting(&pool, &camp.id, &id).await.unwrap();
        start_live_match(&pool, &id, None, None).await.unwrap();

        report_winner(&pool, &camp.id, &id, "hiddenking", None).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert_eq!(points_of(&state, "hiddenking"), [3, 3]);
        assert_eq!(points_of(&state, "archmother"), [1, 1]);
        let recent = recent_matches(&pool, &camp.id, 1).await.unwrap();
        assert_eq!(recent[0].points, worth);

        correct_winner(&pool, &camp.id, &id).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert_eq!(points_of(&state, "hiddenking"), [1, 1], "the win's points swap sides");
        assert_eq!(points_of(&state, "archmother"), [3, 3]);

        reopen_match(&pool, &camp.id, &id).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert!(state.players.iter().all(|p| p.points == 0), "reopening takes both sides' points back");
    }

    #[tokio::test]
    async fn removed_players_leave_the_queue_and_new_matches() {
        let pool = memory_db().await;
        let camp = create_camp(&pool, 1, 10, 4, 2).await.unwrap();
        add_players(&pool, &camp.id, &[1, 2, 3, 4]).await.unwrap();
        start_queue(&pool, &camp.id).await.unwrap();
        let (_, first) = create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        let playing: Vec<(i64, String)> =
            state.open_matches[0].players.iter().map(|p| (p.user_id, p.side.clone())).collect();
        let waiting: Vec<i64> = state.players.iter().filter(|p| p.location == "queued").map(|p| p.user_id).collect();
        let player = |state: &CampState, id: i64| state.players.iter().find(|p| p.user_id == id).unwrap().clone();
        let queued = |state: &CampState| -> Vec<i64> {
            let mut ids: Vec<i64> = state.players.iter().filter(|p| p.location == "queued").map(|p| p.user_id).collect();
            ids.sort();
            ids
        };

        assert_eq!(remove_player(&pool, &camp.id, waiting[0]).await.unwrap(), Removal::Removed);
        assert!(remove_player(&pool, &camp.id, waiting[0]).await.is_err(), "already removed");
        let (leaving, leaving_side) = playing[0].clone();
        assert_eq!(remove_player(&pool, &camp.id, leaving).await.unwrap(), Removal::AfterMatch);
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert_eq!(player(&state, waiting[0]).location, "removed");
        assert!(player(&state, leaving).removed);
        assert_eq!(player(&state, leaving).location, "match_1", "plays their match out");
        assert_eq!(player(&state, waiting[1]).queue_position, Some(0), "the queue closes up");
        assert!(!state.can_create_match(), "one player queued for a 1v1");

        close_voting(&pool, &camp.id, &first).await.unwrap();
        start_live_match(&pool, &first, None, None).await.unwrap();
        report_winner(&pool, &camp.id, &first, &leaving_side, None).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert_eq!(player(&state, leaving).location, "removed", "not back to the queue");
        assert_eq!(player(&state, leaving).points, 1, "keeps what the match gave");
        let mut back = vec![waiting[1], playing[1].0];
        back.sort();
        assert_eq!(queued(&state), back);

        correct_winner(&pool, &camp.id, &first).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert_eq!(player(&state, leaving).location, "removed", "a correction leaves them out");
        assert_eq!(player(&state, leaving).points, 0);
        assert_eq!(queued(&state), back);

        let (_, second) = create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap();
        restore_player(&pool, &camp.id, waiting[0]).await.unwrap();
        assert!(restore_player(&pool, &camp.id, waiting[1]).await.is_err(), "never removed");
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        let mut in_match: Vec<i64> = state.open_matches[0].players.iter().map(|p| p.user_id).collect();
        in_match.sort();
        assert_eq!(in_match, back);
        let restored = player(&state, waiting[0]);
        assert!(!restored.removed);
        assert_eq!((restored.location.as_str(), restored.queue_position), ("queued", Some(0)));

        close_voting(&pool, &camp.id, &second).await.unwrap();
        start_live_match(&pool, &second, None, None).await.unwrap();
        report_winner(&pool, &camp.id, &second, "hiddenking", None).await.unwrap();
        enter_finals(&pool, &camp.id).await.unwrap();
        create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert!(
            state.open_matches[0].players.iter().all(|p| p.user_id != leaving),
            "the finals leave removed players out"
        );
    }

    #[tokio::test]
    async fn cancelling_a_match_puts_the_queue_back() {
        let pool = memory_db().await;
        let camp = create_camp(&pool, 1, 10, 4, 2).await.unwrap();
        add_players(&pool, &camp.id, &[1, 2, 3, 4]).await.unwrap();
        let order = start_queue(&pool, &camp.id).await.unwrap();
        let queue = |state: &CampState| -> Vec<i64> {
            state.players.iter().filter(|p| p.location == "queued").map(|p| p.user_id).collect()
        };

        // A refresh can swap players with the queue; cancelling still restores it.
        let (_, id) = create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap();
        refresh_by_admin(&pool, &camp.id, &id).await.unwrap();
        cancel_match(&pool, &camp.id, &id).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert!(state.open_matches.is_empty());
        assert_eq!(queue(&state), order);
        let gone: Option<i64> = sqlx::query_scalar("SELECT 1 FROM camp_match_players WHERE match_id = ?")
            .bind(&id)
            .fetch_optional(&pool)
            .await
            .unwrap();
        assert!(gone.is_none(), "the match is deleted");

        // The usual reason: someone picked has to leave. The rest move up.
        let (_, id) = create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap();
        assert_eq!(remove_player(&pool, &camp.id, order[0]).await.unwrap(), Removal::AfterMatch);
        cancel_match(&pool, &camp.id, &id).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert_eq!(queue(&state), order[1..]);
        assert_eq!(state.players.iter().find(|p| p.user_id == order[0]).unwrap().location, "removed");
        let (_, id) = create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        let mut picked: Vec<i64> = state.open_matches[0].players.iter().map(|p| p.user_id).collect();
        picked.sort();
        let mut next = order[1..3].to_vec();
        next.sort();
        assert_eq!(picked, next);

        close_voting(&pool, &camp.id, &id).await.unwrap();
        start_live_match(&pool, &id, None, None).await.unwrap();
        report_winner(&pool, &camp.id, &id, "hiddenking", None).await.unwrap();
        assert!(cancel_match(&pool, &camp.id, &id).await.is_err(), "finished matches stay");

        enter_finals(&pool, &camp.id).await.unwrap();
        let (_, final_id) = create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap();
        cancel_match(&pool, &camp.id, &final_id).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert!(state.camp.finals && state.can_create_match(), "the finals match can be made again");
    }

    /// Finishes an open match: votes closed, live, `side` wins with `mvp`.
    async fn play(pool: &SqlitePool, camp_id: &str, match_id: &str, side: &str, mvp: Option<i64>) {
        close_voting(pool, camp_id, match_id).await.unwrap();
        start_live_match(pool, match_id, None, None).await.unwrap();
        report_winner(pool, camp_id, match_id, side, mvp).await.unwrap();
    }

    fn roster(state: &CampState) -> Vec<i64> {
        let mut ids: Vec<i64> = state.open_matches[0].players.iter().map(|p| p.user_id).collect();
        ids.sort();
        ids
    }

    #[tokio::test]
    async fn the_finals_play_the_top_of_the_ranking_match_after_match() {
        let pool = memory_db().await;
        let camp = create_camp(&pool, 1, 10, 4, 2).await.unwrap();
        add_players(&pool, &camp.id, &[1, 2, 3, 4]).await.unwrap();
        start_queue(&pool, &camp.id).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert!(!state.can_enter_finals(), "a scored match first");
        assert!(enter_finals(&pool, &camp.id).await.is_err());

        // Two 1v1s from the queue: 1 beats 2, then 3 beats 4 as MVP. 3 ranks first, then 1.
        reorder_queue(&pool, &camp.id, &[1, 2, 3, 4]).await.unwrap();
        for (winner, loser, mvp) in [(1, 2, None), (3, 4, Some(3))] {
            let (_, id) = create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap();
            let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
            assert_eq!(roster(&state), [winner, loser]);
            let side = state.open_matches[0].players.iter().find(|p| p.user_id == winner).unwrap().side.clone();
            play(&pool, &camp.id, &id, &side, mvp).await;
        }

        enter_finals(&pool, &camp.id).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert!(state.camp.finals && !state.can_enter_finals());
        assert_eq!(next_finalists(&pool, &state).await.unwrap(), [3, 1]);

        // Worth 2 to the winner and nothing to the loser: 3 wins, 1 stays on 1 point.
        let (_, first) = create_match(&pool, &camp.id, 1, MatchPoints { win: 2, loss: 0 }).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert!(state.open_matches[0].row.is_final);
        assert_eq!(roster(&state), [1, 3]);
        assert!(!state.can_create_match() && !state.can_leave_finals(), "one finals match at a time");
        assert!(create_match(&pool, &camp.id, 1, MatchPoints::default()).await.is_err());
        let three = state.open_matches[0].players.iter().find(|p| p.user_id == 3).unwrap().side.clone();
        play(&pool, &camp.id, &first, &three, Some(3)).await;

        // Another finals match, from the ranking again rather than the queue's front (2 and 4).
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert!(state.can_create_match());
        let (_, second) = create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert_eq!(roster(&state), [1, 3]);
        cancel_match(&pool, &camp.id, &second).await.unwrap();

        // 4 catches up with 1 by hand: tied on points and MVPs, 4 played one match fewer and takes
        // the seat.
        adjust_points(&pool, &camp.id, 4, 1).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert_eq!(next_finalists(&pool, &state).await.unwrap(), [3, 4]);

        // Leaving the finals goes back to the queue's front.
        leave_finals(&pool, &camp.id).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert!(!state.camp.finals && state.can_enter_finals());
        let front: Vec<i64> = state.players.iter().filter(|p| p.location == "queued").take(2).map(|p| p.user_id).collect();
        create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert!(!state.open_matches[0].row.is_final);
        let mut front = front;
        front.sort();
        assert_eq!(roster(&state), front);
        assert!(leave_finals(&pool, &camp.id).await.is_err(), "not in the finals");
    }

    #[test]
    fn restored_queue_keeps_the_old_order_then_newcomers() {
        assert_eq!(restored_queue(Some("3,1,2,4"), &[1, 3], &[2, 4]), [3, 1, 2, 4]);
        assert_eq!(restored_queue(Some("3,1,2,4"), &[1], &[5, 2]), [1, 2, 5], "3 and 4 moved on, 5 came back");
        assert_eq!(restored_queue(None, &[1, 3], &[2, 4]), [1, 3, 2, 4]);
    }

    #[tokio::test]
    async fn corrections_never_hide_a_later_penalty() {
        let pool = memory_db().await;
        let camp = create_camp(&pool, 1, 10, 4, 4).await.unwrap();
        add_players(&pool, &camp.id, &[1, 2, 3, 4]).await.unwrap();
        start_queue(&pool, &camp.id).await.unwrap();
        let (_, id) = create_match(&pool, &camp.id, 1, MatchPoints { win: 3, loss: 0 }).await.unwrap();
        close_voting(&pool, &camp.id, &id).await.unwrap();
        start_live_match(&pool, &id, None, None).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        let winner = *sides(&state).iter().find(|(_, side)| side.as_str() == "hiddenking").unwrap().0;
        report_winner(&pool, &camp.id, &id, "hiddenking", None).await.unwrap();

        // The winner's 3 points are taken back as a penalty, so the result can't be undone without them.
        adjust_points(&pool, &camp.id, winner, -3).await.unwrap();
        assert!(correct_winner(&pool, &camp.id, &id).await.is_err());
        assert!(reopen_match(&pool, &camp.id, &id).await.is_err());
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        let points: i64 = state.players.iter().map(|p| p.points).sum();
        assert_eq!(points, 3, "a refused correction changes nobody's points");
    }

    #[tokio::test]
    async fn settings_fall_back_to_env_until_saved() {
        let pool = memory_db().await;
        let config = crate::config::Config {
            discord_token: String::new(),
            deadlock_api_key: None,
            database_url: String::new(),
            deadlock_server_region: Some("SouthAmerica".to_string()),
            enable_custom_match_create: true,
            deadchaps_api_key: None,
            queue_voice_channel_id: Some(5),
            match1_hiddenking_voice_id: None,
            match1_archmother_voice_id: None,
            match2_hiddenking_voice_id: None,
            match2_archmother_voice_id: None,
            web: crate::config::WebConfig {
                bind: String::new(),
                public_url: String::new(),
                discord_client_id: String::new(),
                discord_client_secret: String::new(),
                static_dir: String::new(),
                site_dir: String::new(),
                site_hosts: Vec::new(),
                site_guild_id: None,
                site_lock: None,
                r2: None,
            },
        };
        let env = GuildSettings::from_config(&config);
        let (defaults, saved) = guild_settings(&pool, 1, &env).await.unwrap();
        assert!(!saved);
        assert_eq!(defaults, env);

        let mine = GuildSettings {
            queue_voice_id: None,
            match1_hiddenking_voice_id: Some(11),
            create_lobby: false,
            server_region: None,
            use_draft_tool: false,
            draft_timer_seconds: 60,
            draft_reserve_seconds: 180,
            draft_bans_per_team: 0,
            draft_view: DraftView::Competitive,
            dm_captains: false,
            checkin_channel_id: Some(77),
            ..defaults.clone()
        };
        save_guild_settings(&pool, 1, &mine).await.unwrap();
        assert_eq!(guild_settings(&pool, 1, &env).await.unwrap(), (mine.clone(), true));
        assert_eq!(guild_settings(&pool, 2, &env).await.unwrap(), (defaults, false), "per server");

        let changed = GuildSettings { draft_timer_seconds: 0, ..mine };
        save_guild_settings(&pool, 1, &changed).await.unwrap();
        assert_eq!(guild_settings(&pool, 1, &env).await.unwrap().0, changed);
    }

    #[tokio::test]
    async fn admins_adjust_points_by_hand() {
        let pool = memory_db().await;
        let (camp_id, _) = camp_with_match(&pool).await;

        assert_eq!(adjust_points(&pool, &camp_id, 1, 3).await.unwrap(), 3);
        assert_eq!(adjust_points(&pool, &camp_id, 1, -1).await.unwrap(), 2);
        assert!(adjust_points(&pool, &camp_id, 1, -3).await.is_err(), "can't go below zero");
        assert!(adjust_points(&pool, &camp_id, 1, 0).await.is_err());
        assert!(adjust_points(&pool, &camp_id, 1, MAX_POINT_ADJUSTMENT + 1).await.is_err());
        assert!(adjust_points(&pool, &camp_id, 99, 1).await.is_err(), "not on the roster");

        let state = load_camp(&pool, &camp_id).await.unwrap().unwrap();
        assert_eq!(state.players.iter().find(|p| p.user_id == 1).unwrap().points, 2);
        assert_eq!(player_stats(&pool, &camp_id).await.unwrap()[&1].adjusted, 2);

        let signup = create_camp(&pool, 2, 20, 4, 4).await.unwrap();
        add_players(&pool, &signup.id, &[5]).await.unwrap();
        assert!(adjust_points(&pool, &signup.id, 5, 1).await.is_err(), "only while running");
    }

    #[tokio::test]
    async fn roles_belong_to_the_server_and_carry_over_to_its_next_camp() {
        let pool = memory_db().await;
        let role_of = |state: &CampState, id: i64| state.players.iter().find(|p| p.user_id == id).unwrap().role;
        let first = create_camp(&pool, 1, 10, 4, 4).await.unwrap();
        add_players(&pool, &first.id, &[1, 2]).await.unwrap();
        set_player_role(&pool, &first.id, 1, Some(Role::Tank)).await.unwrap();
        set_player_role(&pool, &first.id, 2, Some(Role::Carry)).await.unwrap();
        set_player_role(&pool, &first.id, 2, None).await.unwrap();
        assert!(set_player_role(&pool, &first.id, 3, Some(Role::Carry)).await.is_err(), "not on the roster");
        let state = load_camp(&pool, &first.id).await.unwrap().unwrap();
        assert_eq!((role_of(&state, 1), role_of(&state, 2)), (Some(Role::Tank), None));
        cancel_camp(&pool, &first.id).await.unwrap();
        assert!(set_player_role(&pool, &first.id, 1, None).await.is_err(), "not an active camp");

        let next = create_camp(&pool, 1, 10, 4, 4).await.unwrap();
        add_players(&pool, &next.id, &[1]).await.unwrap();
        let other_server = create_camp(&pool, 2, 20, 4, 4).await.unwrap();
        add_players(&pool, &other_server.id, &[1]).await.unwrap();
        assert_eq!(role_of(&load_camp(&pool, &next.id).await.unwrap().unwrap(), 1), Some(Role::Tank));
        assert_eq!(role_of(&load_camp(&pool, &other_server.id).await.unwrap().unwrap(), 1), None);
    }

    #[tokio::test]
    async fn overlay_links_are_per_server_and_can_be_replaced() {
        let pool = memory_db().await;
        let first = overlay_token(&pool, 1).await.unwrap();
        assert_eq!(first.len(), 32);
        assert_eq!(overlay_token(&pool, 1).await.unwrap(), first, "kept once made");
        assert_ne!(overlay_token(&pool, 2).await.unwrap(), first, "one per server");
        assert_eq!(overlay_guild(&pool, &first).await.unwrap(), Some(1));

        let second = reset_overlay_token(&pool, 1).await.unwrap();
        assert_ne!(second, first);
        assert_eq!(overlay_guild(&pool, &first).await.unwrap(), None, "the old link stops working");
        assert_eq!(overlay_guild(&pool, &second).await.unwrap(), Some(1));
    }

    #[tokio::test]
    async fn starting_the_queue_spreads_the_saved_roles() {
        let pool = memory_db().await;
        let camp = create_camp(&pool, 1, 10, 24, 12).await.unwrap();
        let roster: Vec<i64> = (1..=24).collect();
        add_players(&pool, &camp.id, &roster).await.unwrap();
        // Four of each role for four teams of 6; the other twelve have none.
        for (i, role) in Role::ALL.into_iter().enumerate() {
            for user_id in (1..=4).map(|n| n + 4 * i as i64) {
                set_player_role(&pool, &camp.id, user_id, Some(role)).await.unwrap();
            }
        }

        let order = start_queue(&pool, &camp.id).await.unwrap();

        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        let role_of = |id: &i64| state.players.iter().find(|p| p.user_id == *id).unwrap().role;
        for team in order.chunks(6) {
            for role in Role::ALL {
                assert!(team.iter().any(|id| role_of(id) == Some(role)), "{role:?} in {team:?}");
            }
        }
    }

    #[tokio::test]
    async fn manual_draft_blocks_the_tool_draft_and_ending_waits_for_matches() {
        let pool = memory_db().await;
        let (camp_id, match_id) = camp_with_match(&pool).await;
        assert!(set_manual_draft(&pool, &match_id).await.is_err(), "the vote is still open");

        close_voting(&pool, &camp_id, &match_id).await.unwrap();
        set_manual_draft(&pool, &match_id).await.unwrap();
        let state = load_camp(&pool, &camp_id).await.unwrap().unwrap();
        let open = &state.open_matches[0].row;
        assert!(open.draft_manual && open.draft_started() && open.draft_url.is_none());
        assert!(set_manual_draft(&pool, &match_id).await.is_err());
        let draft = CreatedDraft {
            spectator_url: "https://draft.example/x".to_string(),
            join_url: "https://draft.example/x?key=k".to_string(),
        };
        assert!(set_draft(&pool, &match_id, &draft).await.is_err(), "already drafted by hand");

        start_live_match(&pool, &match_id, None, None).await.unwrap();
        assert!(end_camp(&pool, &camp_id).await.is_err(), "no scored match yet");
        report_winner(&pool, &camp_id, &match_id, "hiddenking", None).await.unwrap();
        create_match(&pool, &camp_id, 1, MatchPoints::default()).await.unwrap();
        assert!(end_camp(&pool, &camp_id).await.is_err(), "a match is open");
        let info = load_match_info(&pool, &match_id, 1).await.unwrap();
        assert!(info.row.draft_manual);
        assert_eq!(list_matches(&pool, &camp_id).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn admin_refreshes_an_open_vote() {
        let pool = memory_db().await;
        let (camp_id, match_id) = camp_with_match(&pool).await;
        set_s_rank(&pool, &camp_id, &[1, 2]).await.unwrap();
        vote_refresh_choice(&pool, &match_id, 3, false).await.unwrap();

        refresh_by_admin(&pool, &camp_id, &match_id).await.unwrap();

        let state = load_camp(&pool, &camp_id).await.unwrap().unwrap();
        let open = &state.open_matches[0];
        assert!(open.row.refresh_used && open.row.refreshed_by_admin && !open.row.vote_closed_by_admin);
        assert!(open.votes.is_empty(), "votes for the old teams are dropped");
        assert_eq!(open.players.len(), 4, "same players");
        assert_eq!(open.players.iter().filter(|p| p.side == "hiddenking").count(), 2);
        assert_eq!(open.players.iter().filter(|p| p.is_captain).count(), 2);

        assert!(refresh_by_admin(&pool, &camp_id, &match_id).await.is_err(), "only once");
        assert!(close_voting(&pool, &camp_id, &match_id).await.is_err());
        assert!(matches!(
            vote_refresh_choice(&pool, &match_id, 4, true).await.unwrap(),
            RefreshOutcome::AlreadyUsed
        ));
        let other = create_camp(&pool, 2, 20, 24, 12).await.unwrap();
        assert!(refresh_by_admin(&pool, &other.id, &match_id).await.is_err(), "another camp's match");
    }

    /// Gives a player `n` more finished matches of the camp, each with only them in it.
    async fn pad_matches(pool: &SqlitePool, camp_id: &str, user_id: i64, n: usize) {
        for i in 0..n {
            let match_id = format!("PAD{user_id}X{i}");
            sqlx::query(
                "INSERT INTO camp_matches (id, camp_id, slot, status, refresh_used, is_final, winner_side, completed_at)
                 VALUES (?, ?, 1, 'completed', 1, 0, 'hiddenking', 0)",
            )
            .bind(&match_id)
            .bind(camp_id)
            .execute(pool)
            .await
            .unwrap();
            sqlx::query("INSERT INTO camp_match_players (match_id, user_id, side) VALUES (?, ?, 'hiddenking')")
                .bind(&match_id)
                .bind(user_id)
                .execute(pool)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn an_admin_picks_the_slot_of_a_new_match() {
        let pool = memory_db().await;
        // A 1v1 camp of 4: two matches at once.
        let camp = create_camp(&pool, 1, 10, 4, 2).await.unwrap();
        add_players(&pool, &camp.id, &[1, 2, 3, 4]).await.unwrap();
        start_queue(&pool, &camp.id).await.unwrap();
        let points = MatchPoints::default();
        assert!(create_match_in_slot(&pool, &camp.id, 1, points, Some(3)).await.is_err());

        let (_, second) = create_match_in_slot(&pool, &camp.id, 1, points, Some(2)).await.unwrap();
        assert!(
            create_match_in_slot(&pool, &camp.id, 1, points, Some(2)).await.is_err(),
            "slot 2 is taken"
        );
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert_eq!(state.queued_count(), 2, "a refused match takes nobody from the queue");
        let (_, first) = create_match(&pool, &camp.id, 1, points).await.unwrap();

        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        let slot = |id: &str| state.open_matches.iter().find(|m| m.row.id == id).unwrap().row.slot;
        assert_eq!((slot(&first), slot(&second)), (1, 2), "the first free slot when none is picked");
        let in_slot_2 = state.players.iter().filter(|p| p.location == "match_2").count();
        assert_eq!(in_slot_2, 2);
    }

    #[tokio::test]
    async fn a_camp_starts_with_one_match_of_players_and_takes_more_later() {
        let pool = memory_db().await;
        // A 1v1 camp of up to 4.
        let camp = create_camp(&pool, 1, 10, 4, 2).await.unwrap();
        add_players(&pool, &camp.id, &[1]).await.unwrap();
        assert!(start_queue(&pool, &camp.id).await.is_err(), "not enough for a match");
        add_players(&pool, &camp.id, &[2]).await.unwrap();
        start_queue(&pool, &camp.id).await.unwrap();
        let (_, first) = create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap();

        assert_eq!(add_players(&pool, &camp.id, &[3, 3, 1]).await.unwrap(), (vec![3], vec![3, 1]));
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert_eq!(queue_order(&state), vec![3]);
        remove_player(&pool, &camp.id, 3).await.unwrap();
        assert_eq!(
            add_players(&pool, &camp.id, &[4, 5, 6]).await.unwrap(),
            (vec![4, 5], vec![6]),
            "removed players leave room"
        );
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        assert_eq!(queue_order(&state), vec![4, 5], "at the end of the queue");

        close_voting(&pool, &camp.id, &first).await.unwrap();
        start_live_match(&pool, &first, None, None).await.unwrap();
        report_winner(&pool, &camp.id, &first, "hiddenking", None).await.unwrap();
        let (_, second) = create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        let open = state.open_matches.iter().find(|m| m.row.id == second).unwrap();
        let mut playing: Vec<i64> = open.players.iter().map(|p| p.user_id).collect();
        playing.sort();
        assert_eq!(playing, vec![4, 5], "the newcomers played fewer matches");
    }

    #[tokio::test]
    async fn refresh_pulls_in_queued_players_who_played_less() {
        let pool = memory_db().await;
        let camp = create_camp(&pool, 1, 10, 4, 2).await.unwrap();
        add_players(&pool, &camp.id, &[1, 2, 3, 4]).await.unwrap();
        start_queue(&pool, &camp.id).await.unwrap();
        let (_, match_id) = create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap();
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        let mut playing: Vec<i64> = state.open_matches[0].players.iter().map(|p| p.user_id).collect();
        let mut waiting = queue_order(&state);
        for user_id in &playing {
            pad_matches(&pool, &camp.id, *user_id, 2).await;
        }
        pad_matches(&pool, &camp.id, waiting[1], 1).await;

        let mut change = refresh_by_admin(&pool, &camp.id, &match_id).await.unwrap();

        change.joined.sort();
        change.left.sort();
        playing.sort();
        waiting.sort();
        assert_eq!(change, RefreshChange { joined: waiting, left: playing.clone() });
        let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
        let mut queued = queue_order(&state);
        queued.sort();
        assert_eq!(queued, playing);
    }

    #[tokio::test]
    async fn refresh_draws_from_the_queue_but_waiters_keep_their_seat() {
        let mut outcomes = std::collections::HashSet::new();
        for _ in 0..30 {
            let pool = memory_db().await;
            // A 1v1 camp of 4: two play, two wait.
            let camp = create_camp(&pool, 1, 10, 4, 2).await.unwrap();
            add_players(&pool, &camp.id, &[1, 2, 3, 4]).await.unwrap();
            start_queue(&pool, &camp.id).await.unwrap();
            let (_, match_id) = create_match(&pool, &camp.id, 1, MatchPoints::default()).await.unwrap();
            let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
            let playing: Vec<i64> = state.open_matches[0].players.iter().map(|p| p.user_id).collect();
            let waiting = queue_order(&state);
            // In the match, one played no match yet and one played once. In the queue, one played
            // twice and one once.
            for (user_id, matches) in [(playing[1], 1), (waiting[0], 2), (waiting[1], 1)] {
                pad_matches(&pool, &camp.id, user_id, matches).await;
            }

            let change = refresh_by_admin(&pool, &camp.id, &match_id).await.unwrap();

            let state = load_camp(&pool, &camp.id).await.unwrap().unwrap();
            let seated: Vec<i64> = state.open_matches[0].players.iter().map(|p| p.user_id).collect();
            assert_eq!(seated.len(), 2);
            assert!(seated.contains(&playing[0]), "who played least keeps the seat");
            assert!(!seated.contains(&waiting[0]), "nobody who played more than the match");
            let location = |id: i64| state.players.iter().find(|p| p.user_id == id).unwrap().location.clone();
            if change.joined.is_empty() {
                assert_eq!(change, RefreshChange::default());
                assert_eq!(queue_order(&state), waiting, "the queue is untouched");
            } else {
                assert_eq!(change, RefreshChange { joined: vec![waiting[1]], left: vec![playing[1]] });
                assert_eq!(queue_order(&state), [playing[1], waiting[0]], "who lost the seat goes first");
                assert_eq!(location(waiting[1]), "match_1");
            }
            outcomes.insert(change.joined.is_empty());
        }
        assert_eq!(outcomes.len(), 2, "the open seat goes to the match player or the queued one");
    }

    #[tokio::test]
    async fn mvp_comes_with_the_result_and_only_the_latest_changes() {
        let pool = memory_db().await;
        let (camp_id, first) = camp_with_match(&pool).await;
        let team = |state: &CampState, side: &str| -> Vec<i64> {
            let mut ids: Vec<i64> = sides(state).into_iter().filter(|(_, s)| s == side).map(|(id, _)| id).collect();
            ids.sort();
            ids
        };
        let state = load_camp(&pool, &camp_id).await.unwrap().unwrap();
        let (hk, am) = (team(&state, "hiddenking"), team(&state, "archmother"));
        close_voting(&pool, &camp_id, &first).await.unwrap();
        start_live_match(&pool, &first, None, None).await.unwrap();
        assert!(
            report_winner(&pool, &camp_id, &first, "hiddenking", Some(99)).await.is_err(),
            "the MVP plays in the match"
        );
        assert!(
            report_winner(&pool, &camp_id, &first, "hiddenking", Some(am[0])).await.is_err(),
            "the MVP won it"
        );
        report_winner(&pool, &camp_id, &first, "hiddenking", Some(hk[0])).await.unwrap();
        assert_eq!(player_stats(&pool, &camp_id).await.unwrap()[&hk[0]].mvps, 1);

        let view = change_mvp(&pool, &camp_id, &first, hk[1]).await.unwrap();
        assert_eq!(view.winner_side, "hiddenking");
        let stats = player_stats(&pool, &camp_id).await.unwrap();
        assert_eq!((stats[&hk[0]].mvps, stats[&hk[1]].mvps), (0, 1));
        assert!(change_mvp(&pool, &camp_id, &first, 99).await.is_err());
        assert!(change_mvp(&pool, &camp_id, &first, am[1]).await.is_err(), "not from the losers");
        assert_eq!(recent_matches(&pool, &camp_id, 1).await.unwrap()[0].mvp_user_id, Some(hk[1]));

        // A corrected winner loses the MVP, who was on the side that now lost.
        correct_winner(&pool, &camp_id, &first).await.unwrap();
        assert_eq!(recent_matches(&pool, &camp_id, 1).await.unwrap()[0].mvp_user_id, None);
        change_mvp(&pool, &camp_id, &first, am[0]).await.unwrap();
        correct_winner(&pool, &camp_id, &first).await.unwrap();
        change_mvp(&pool, &camp_id, &first, hk[1]).await.unwrap();

        // A newer result locks the older MVP; reopening clears the MVP. Results are timed to the
        // second, so the first one is moved back to keep "latest" unambiguous.
        sqlx::query("UPDATE camp_matches SET completed_at = completed_at - 60 WHERE id = ?")
            .bind(&first)
            .execute(&pool)
            .await
            .unwrap();
        let (_, second) = create_match(&pool, &camp_id, 1, MatchPoints::default()).await.unwrap();
        let state = load_camp(&pool, &camp_id).await.unwrap().unwrap();
        let winners = team(&state, "archmother");
        close_voting(&pool, &camp_id, &second).await.unwrap();
        start_live_match(&pool, &second, None, None).await.unwrap();
        report_winner(&pool, &camp_id, &second, "archmother", Some(winners[0])).await.unwrap();
        assert!(change_mvp(&pool, &camp_id, &first, hk[0]).await.is_err(), "not the latest");
        change_mvp(&pool, &camp_id, &second, winners[1]).await.unwrap();
        reopen_match(&pool, &camp_id, &second).await.unwrap();
        let info = load_match_info(&pool, &second, 1).await.unwrap();
        assert_eq!(info.row.mvp_user_id, None);
        let mvps: i64 = player_stats(&pool, &camp_id).await.unwrap().values().map(|s| s.mvps).sum();
        assert_eq!(mvps, 1, "only the first match's MVP is left");
    }
}
