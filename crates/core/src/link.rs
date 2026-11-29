use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

use tokio::sync::broadcast;

use crate::db::MatchPoints;
use crate::queue::{CampSize, Role};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Servers whose camp just changed, so open admin pages reload it right away instead of polling.
#[derive(Clone)]
pub struct Changes(broadcast::Sender<u64>);

impl Changes {
    pub fn new() -> Self {
        Self(broadcast::channel(64).0)
    }

    /// Something on this server's camp changed: an admin action, a Discord button, the Queue
    /// voice channel. Nobody listening is fine.
    pub fn notify(&self, guild_id: u64) {
        let _ = self.0.send(guild_id);
    }

    /// Server IDs as their camps change. A listener that falls behind gets `Lagged`: it missed
    /// some, so it should reload anyway.
    pub fn subscribe(&self) -> broadcast::Receiver<u64> {
        self.0.subscribe()
    }
}

impl Default for Changes {
    fn default() -> Self {
        Self::new()
    }
}

/// A channel of a server, by ID and name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Channel {
    pub id: u64,
    pub name: String,
}

/// How a Discord user appears on the admin page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    /// Server nickname, else Discord display name, else username.
    pub name: String,
    pub avatar_url: String,
}

/// A server member, for adding players.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerMember {
    pub id: u64,
    pub profile: Profile,
    /// The member's Discord roles, by ID.
    pub roles: Vec<u64>,
}

/// A Discord role of a server, by ID and name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuildRole {
    pub id: u64,
    pub name: String,
}

/// An admin action on a camp, from the admin page. The bot makes the change and updates Discord.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CampAction {
    /// `points` go to each player when the match ends: `win` to the winners, `loss` to the losers.
    /// In the finals, the match is played by the top of the ranking instead of the queue's front.
    /// `slot` (1 or 2, one per stream) picks where it goes; `None` takes the first free one.
    CreateMatch { points: MatchPoints, slot: Option<i64> },
    /// From now on every new match is played by the top of the ranking, one at a time.
    EnterFinals,
    /// Back to matches from the queue. Not while a finals match is open.
    LeaveFinals,
    /// Ends the refresh vote now and keeps the teams.
    CloseVote { match_id: String },
    /// Ends the refresh vote now by re-sorting the teams, as if the refresh had passed.
    RefreshTeams { match_id: String },
    StartDraft { match_id: String },
    StartMatch { match_id: String },
    /// `side` is `hiddenking` or `archmother`. The MVP, one of the winners, breaks ties in points
    /// in the final ranking.
    ReportWinner { match_id: String, side: String, mvp_user_id: Option<u64> },
    CorrectWinner { match_id: String },
    /// The latest result only, while the camp runs. One of its winners.
    ChangeMvp { match_id: String, user_id: u64 },
    ReopenMatch { match_id: String },
    /// An open match (voting, draft or live) undone: deleted, its players back in the queue where
    /// they were before it. Players an admin removed stay out.
    CancelMatch { match_id: String },
    /// Signup only. Users already on the roster, or past the camp's size, are skipped.
    AddPlayers { user_ids: Vec<u64> },
    /// Signup only: the players of one of the server's selections, with their categories and
    /// roles (`presets::apply`).
    ApplyPreset { preset_id: i64 },
    /// Before the queue starts, off the roster. While the camp runs, out of the queue and of new
    /// matches (after their open match, if in one); points and matches stay.
    RemovePlayer { user_id: u64 },
    /// Running only: a removed player back at the end of the queue.
    RestorePlayer { user_id: u64 },
    /// Signup or running; matches created afterwards use it. S rank takes away SS rank.
    SetSRank { user_id: u64, s_rank: bool },
    /// Like `SetSRank`. SS-rank players captain their team, two a team at most; SS rank takes away
    /// S rank.
    SetSsRank { user_id: u64, ss_rank: bool },
    /// Signup or running. The role is kept per server, for later camps too; `None` clears it.
    SetRole { user_id: u64, role: Option<Role> },
    /// Running only. Adds `delta` points by hand (negative takes them); never below zero.
    AdjustPoints { user_id: u64, delta: i64 },
    StartQueue,
    /// The queue in a new order: exactly the players queued now. Holds until the next result.
    ReorderQueue { user_ids: Vec<u64> },
    /// Mentions, in the camp's channel, the players of a match who haven't voted yet.
    RemindVoters { match_id: String },
    /// Posts the camp's check-in message (Entrar na fila / Sair da fila) in the server's check-in
    /// channel, again if it's already there. From then on matches only take players who are in.
    PostCheckin,
    /// Deletes the check-in message: matches take whoever is queued again.
    StopCheckin,
    /// Puts a player in or out of the check-in, as if they pressed the button.
    SetCheckedIn { user_id: u64, checked_in: bool },
    /// Soft: the camp keeps its data and can be resumed.
    CancelCamp,
    ResumeCamp,
    /// Posts the final ranking. Can't be undone.
    EndCamp,
}

/// What the web admin asks of the running bot, answered through its Discord connection.
pub trait BotLink: Send + Sync {
    /// Whether the bot is in this server.
    fn in_guild(&self, guild_id: u64) -> bool;

    /// Told whenever a server's camp changes, wherever the change came from.
    fn changes(&self) -> &Changes;

    /// Profiles of these users in a server. Users Discord can't find are left out.
    fn profiles<'a>(
        &'a self,
        guild_id: u64,
        user_ids: &'a [u64],
    ) -> BoxFuture<'a, HashMap<u64, Profile>>;

    /// Runs an admin action on a camp of this server: the database change plus everything the
    /// bot does in Discord for it (messages, voice moves, captain DMs). Errors are for the admin.
    fn act<'a>(
        &'a self,
        guild_id: u64,
        camp_id: &'a str,
        action: CampAction,
    ) -> BoxFuture<'a, anyhow::Result<()>>;

    /// Text channels of a server, in Discord's order.
    fn text_channels(&self, guild_id: u64) -> Vec<Channel>;

    /// Voice channels of a server, in Discord's order.
    fn voice_channels(&self, guild_id: u64) -> Vec<Channel>;

    /// Every member of a server except bots. Errors are for the admin.
    fn members(&self, guild_id: u64) -> BoxFuture<'_, anyhow::Result<Vec<ServerMember>>>;

    /// A server's roles members can be given, highest first: no @everyone, no bot roles.
    fn roles(&self, guild_id: u64) -> Vec<GuildRole>;

    /// Users in the server's Queue voice channel right now.
    fn queue_voice_members(&self, guild_id: u64) -> BoxFuture<'_, Vec<u64>>;

    /// Opens signup for a new camp in a text channel of this server and posts its message there.
    /// Returns the camp ID. A server has one active camp at a time.
    fn create_camp<'a>(
        &'a self,
        guild_id: u64,
        channel_id: u64,
        size: CampSize,
    ) -> BoxFuture<'a, anyhow::Result<String>>;
}
