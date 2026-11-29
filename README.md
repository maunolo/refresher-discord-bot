# Deadlock camp bot

Runs a **24- or 30-player Deadlock camp** as a queue: two concurrent 6v6 custom matches, a one-time team refresh vote, SS rank captains, saved player selections, pick/ban drafts, SQLite persistence and a points leaderboard. There are also **4-player test** sizes: **4-1v1** (two matches at once) and **4-2v2**.

Admins run the camp from a **web admin page** (sign in with Discord). In Discord, players see the queue and their matches, vote on refreshing the teams, and captains get their draft links. Heroes are picked in Deadlock.

## Setup

1. Create an application and bot in the [Discord Developer Portal](https://discord.com/developers/applications). On the **Bot** page, turn on **Server Members Intent**: the admin page lists the server's members to add players. No other privileged intent is needed.
2. Invite the bot with: View Channels, Send Messages, Embed Links, Connect, Move Members, and Manage Channels if you want it to create the voice channels.
3. In the application's **OAuth2** page, copy the **Client ID**, reset and copy the **Client Secret**, and add the redirect `http://localhost:8080/auth/callback` (or `{WEB_PUBLIC_URL}/auth/callback` if you change the address).
4. Copy `.env.example` to `.env` and set `DISCORD_TOKEN`, `DISCORD_CLIENT_ID` and `DISCORD_CLIENT_SECRET`. Leave `ENABLE_CUSTOM_MATCH_CREATE=false` until you need a real Deadlock lobby (then the IP limit is **10 creates per hour** without a key); `DEADLOCK_API_KEY` is optional, but without it the [match scoreboards](#match-scoreboards) can ask Steam only 3 times an hour. Set `DEADCHAPS_API_KEY` for the bot to create drafts (see [Drafts](#drafts)). The voice channel, lobby and region values in `.env` are only defaults: each server can change them on the admin page's **Configurações**.
5. Build the admin page once (needs [Node.js](https://nodejs.org) 20 or newer): `cd web`, `npm install`, `npm run build`. The server serves `web/dist` (change it with `WEB_STATIC_DIR`).
6. Install Rust (`https://rustup.rs`), then from the repo root:

```bash
cargo run
```

Open `http://localhost:8080` and sign in. The first start creates `data/camps.db`.

## Deploying on Railway

The repo deploys as one Railway service: the [Dockerfile](Dockerfile) builds the admin page and the bot, and [railway.json](railway.json) tells Railway to use it. Pushing to `main` redeploys.

1. Create a service from this GitHub repo (branch `main`).
2. Add a volume mounted at `/data`; the database is `/data/camps.db` (set in the Dockerfile). Without it, every deploy starts from an empty database.
3. Generate a domain for port `8080`, and add `https://<domain>/auth/callback` to the Discord application's OAuth2 redirects.
4. Variables: `DISCORD_TOKEN`, `DISCORD_CLIENT_ID`, `DISCORD_CLIENT_SECRET`, `WEB_PUBLIC_URL=https://<domain>`, and `DEADCHAPS_API_KEY` for drafts. The other `.env` settings are optional defaults (servers can override them on **Configurações**). `WEB_BIND`, `WEB_STATIC_DIR`, `SITE_DIR` and `DATABASE_URL` already come from the image. For the public site, see [Public site](#public-site).

`WEB_PUBLIC_URL` must be the domain admins open: sign-in sends Discord `{WEB_PUBLIC_URL}/auth/callback`, so with a custom domain, set it to that domain and register that callback. Signing in on any other domain of the service fails.

Run only one copy of the bot per token: stop a local `cargo run` while the deployed one is up.

To preview a branch without a second bot on the token, deploy it as a separate service with no Discord variables running the demo (see [Working on the page](#working-on-the-page)): variables `BUILD_DEMO=true` (the image then also builds `./refresher-demo`), `DEMO_BIND=0.0.0.0:8080` and `WEB_PUBLIC_URL=https://<its domain>`, and start command `./refresher-demo`. Open `/demo/login` to sign in and `/site/` for the public site. Its camp lives in memory and starts over on each deploy.

## Admin page

Anyone with **Manage Server** in a server the bot is in can sign in and run that server's camps. A sign-in lasts 12 hours; sign in again to pick up permission changes.

- **Camps:** every camp of the server. **Novo camp** opens signup in a text channel you pick (it starts on the channel of the server's latest camp, if that channel still exists), with a size (24, 30, 4-1v1, 4-2v2) and, optionally, a selection to fill the roster with (see [Selections](#selections)); a server has one active camp at a time. **Cancelar** keeps the roster, queue and points so the camp can be resumed with **Retomar**. **Encerrar** posts the final ranking and can't be undone.
- **Jogadores:** during signup, pick players from the server's members (everyone not on the roster yet, filtered by the name you type and by a Discord role: the picker starts on a role named like *player* or *jogador*, if the server has one, and keeps the role picked last, or **Todos os membros**, per server in the browser), add everyone in the Queue voice channel at once, fill the roster from a saved selection or save it as one, pick each player's category (S or SS rank, see [Categories and captains](#categories-and-captains)) and main role (see [Roles](#roles)), remove players, and **Iniciar fila** once there are players for one match (12, or 2 or 4 in a test camp); the rest can join later. After that, the roster with points, matches played and where each player is, and the same member search and Queue voice button to add players up to the camp's size (removed players don't count): they join the end of the queue with no points and no matches, so they're picked ahead of everyone who played more, and the bot announces them in the camp's channel and moves them to the Queue voice channel if they're in voice. Both lists can be filtered by name and by role. Categories and roles can still change; they apply to teams made afterwards (a new match or a refresh). **Ajustar pontos** adds or takes points by hand (for corrections or penalties, up to 50 at a time, never below zero); the bot announces each change in the camp's channel, and it counts for the ranking and for who plays the finals. **Remover** takes a player out of the running camp: out of the queue now, or, if they're in a match, once it ends (they don't go back to the queue or the Queue voice channel). They're never picked again, the finals included, but keep their points and matches in the ranking, marked *Removido*. **Devolver** brings them back at the end of the queue. The bot announces both in the camp's channel.
- **Ao vivo:** both match slots, the queue (→ marks who the next match takes), the last results and the ranking. **Criar partida** (**Criar partida da final** in the finals), **Entrar na final** / **Sair da final**, ending a refresh vote early (**Manter times** or **Sortear de novo**), **Iniciar draft**, **Iniciar partida**, the winner buttons (which ask for the match's MVP), **Trocar vencedor** / **Reabrir** / **Trocar MVP** on the latest result, and **Cancelar partida** on an open match (voting, draft or live): it's deleted, no one gets points, and its players go back to the queue where they were before it, even after a refresh. The bot marks its Discord message as cancelled and moves whoever is in voice to Queue. To swap out a player who was just picked, remove them (Jogadores) and cancel the match; the next match then comes from the queue without them. With no match open, **Encerrar camp** ends it from here. Each card links to its page (match details, Fila, Partidas, Ranking). Buttons that can't be used yet say why, and actions that change a lot ask first.
- **Fila:** the queue in order, with each player's matches played, and the [check-in](#check-in) message: post it, post it again, turn it off, put players in or out. Move players with ↑, ↓ and *topo*, or drag them on a computer; the new order stays on the page until **Salvar ordem**, which also updates the queue message in Discord. If a match starts or ends meanwhile, saving is blocked so nobody is dropped. The order only counts among players with the same number of matches played: whoever played fewer is picked first anyway. After each result the queue is rebuilt by matches played, players who were waiting keeping this order among equals.
- **Elenco:** selections of players saved before any camp: a name, up to 30 members, and each one's category and main role. Edit or delete them here; pick one when creating a camp or during signup (see [Selections](#selections)).
- **Partidas:** every match of the camp, open ones first. A match's page shows each player's vote (Refresh, Manter or waiting) with tallies, the next step for its stage, **Lembrar quem falta votar** (mentions only the players who haven't voted), **Fechar e manter times**, the draft links and the party code. Finished matches show the result and, for the latest one, the corrections.
- **Ranking:** every player by points, with MVPs, wins, matches played and win rate; manual adjustments show in parentheses, and **Ajustar** opens the same points dialog as Jogadores. Equal points are broken by MVPs, then by fewer matches played, then by more wins; players equal on all four share a place. The public site's ranking has the same columns, order and places.
- **Overlays:** per server, the OBS browser sources (see [OBS overlays](#obs-overlays)): the links of the vote and ranking overlays, and the commentators' cameras. Set the VDO.Ninja room (pasting its link fills the name and password, and checks the password against the link's `hash`), list one camera per commentator (a name for the screen and the VDO.Ninja ID; pasting their link takes the ID, **Gerar ID** makes one, and **Link do comentarista** copies the link they open to send their camera), and pick each stream's left and right camera. **Salvar câmeras** updates open overlays within seconds. What another admin saves shows up on the page at once, with your unsaved changes kept on top, and saving sends only your changes over the latest saved cameras, so two admins picking cameras for different streams never undo each other. Each stream has its OBS link, a **Prévia** over the commentators' art, and **Teste do layout** with colored boxes coming and going instead of cameras. **Replays** (with the `R2_*` variables set, see [Replay clips](#replay-clips)): upload a clip (MP4 with H.264 and AAC, or WebM, up to 1 GB; the page reads its length and refuses a video the browser can't show), then **Tocar na** FARINHAGM, NOKEIMEE or DRK34, or **Em todas**, plays it on those streams' replay overlays; each stream shows what it plays, with **Parar**. **Prévia** plays a clip on the page, and **Apagar** deletes it from the bucket. **Volume** sets how loud each stream's overlay plays the clips (a slider from 0 to 100%, and **Mudo**), saved as the slider rests.
- **Configurações:** per server. The five voice channels the bot moves players to (*Automático* finds or creates them by name), whether starting a match creates the Deadlock lobby and in which region, whether the bot creates drafts on DeadChaps, the drafts' rules (see [Drafts](#drafts)), whether captains get the draft link by DM, and the text channel of the [check-in](#check-in) message. Until an admin saves, a server uses the `.env` values. Changes apply from the next action; a draft already created keeps its rules.
- **Site:** only for the server in `SITE_GUILD_ID`. The selected camp's four info cards for the [public site](#public-site), in Portuguese, English and Spanish, and **Usar os dados deste camp no site**, which makes the site show this camp's ranking and match history. It also says how many finished matches have their [scoreboard](#match-scoreboards) yet. With `SITE_LOCK` set, **Acesso ao site** says whether the site asks for its login, with **Liberar o site** to open it to everyone and **Bloquear de novo** to lock it again.
- **Regras:** the queue and match rules written out in Portuguese: starting the queue, who plays, the team split, the refresh vote and what a refresh changes, the requeue after a result, the ranking, the finals, and a 30-player example. It opens even with no camp selected.

Each match, the queue and each camp have an **Abrir no Discord** link to their message.

The page updates as soon as anything changes: an admin's action here or in another tab, a player's vote or button in Discord, someone joining the Queue voice channel during signup. The server streams a notice per change (`/api/guilds/{guild_id}/events`) and the page reloads what it shows; the header says **Tempo real** while that stream is up. If it drops, the header says **Reconectando…** and the page reloads every 4 seconds until it's back. A reload that brings nothing new doesn't redraw the page, and the action status floats at the bottom instead of pushing the page down.

Every action also does its Discord side: the camp and match messages are redrawn, the channel gets an announcement, players are moved between voice channels, and captains get their draft DMs. Actions in the same server run one at a time, so two admins can't step on each other.

## In Discord

The camp's text channel gets:

- **The queue message:** the roster during signup, then the queue in order with who goes next, and the open matches. No buttons. With the check-in on, players who aren't in are marked *fora da fila*.
- **One message per match:** teams with captains (👑), the refresh vote count, the spectator draft link and the party code. Its buttons are only the players': **Refresh** / **Manter times** while the vote is open, and **👑 Link do capitão** once the draft exists.
- Announcements when a match is created, the vote ends, the draft starts, a match goes live, a winner is reported or corrected, and the final ranking.

With a **Canal da fila** picked on **Configurações**, that channel gets the camp's **check-in message** (see [Check-in](#check-in)): **Entrar na fila** / **Sair da fila**, and who is in.

The buttons answer at once, privately, even when many players press them together; the messages they change update a moment later, once for a burst of presses.

There are no slash commands. On startup the bot clears the old `/camp` command from each server and strips the admin buttons from existing camp messages; any old admin button still clicked answers with a link to the admin page.

## Match flow

1. Admin fills the roster, up to 24, 30, or 4 (test), with at least one match's worth of players, then **Iniciar fila**. More players can join while the camp runs, at the end of the queue. The roster is shuffled into the camp's teams, with SS rank, S rank and roles split evenly over them (see below), and posted; nobody is placed into a match yet.
2. **Criar partida** pulls the next group from the queue (12, 4 in a 2v2 test, or 2 in a 1v1 test) and sorts Hiddenking / Archmother, giving each team one of each role where it can (see [Roles](#roles)). It takes the queued players who have played the fewest matches in the camp, in queue order among equals, whatever their category, with at most two SS rank a team (a fifth SS waits for a later match, unless the match can't be filled without them), and moves them into their team voice channels so each team can talk over the refresh vote. A second concurrent match can be created while a slot is free. Each slot is one stream (slot 1 FARINHAGM, slot 2 NOKEIMEE): the dialog picks the slot, the first free one by default, a taken one can't be picked, and the match card shows its stream. The finals match can go in either slot too. The dialog also sets what the match is worth, points for each winner and for each loser: **Classificatórias** (+2 / +1, picked outside the finals), **Finais** (+3 / +1, picked in the finals) or **Personalizado**, any value from 0 to 10. The match's message in Discord and its card show it. With 30 players, leftover players stay in queue until the next match.
3. Players in a match each vote once in Discord: **Refresh** or **Manter times**. If at least 6 of the match's 12 players vote refresh, from either side (2 in a 2v2 test, 1 in a 1v1 test), teams are re-sorted, still splitting SS and S rank players evenly, and the refresh can bring players in from the queue (see [Refresh](#refresh)). When everyone has voted, or a refresh can no longer pass, voting ends. An admin can also end it early (for when someone can't vote): **Manter times** keeps the teams as they are, **Sortear de novo** re-sorts them as if the refresh had passed (same queue rule, categories split evenly, new captains, votes dropped). Each match only votes once.
4. **Iniciar draft** creates a private pick/ban draft on [DeadChaps](https://www.deadchaps.gg/draft) (needs `DEADCHAPS_API_KEY`), gives the captains its invite link (by DM, unless turned off on **Configurações**, and always on the match message's **Link do capitão** button; the channel messages don't mention it), posts the spectator link and puts anyone out of place back in the team voice channels. With the draft tool turned off on **Configurações**, it becomes **Iniciar draft manual**: the bot gathers the players the same way and announces the draft, and the admin sends the captains a draft link themselves, like the party code without the automatic lobby.
5. **Iniciar partida** marks the match live. If the server has the lobby turned on (**Configurações**, default `ENABLE_CUSTOM_MATCH_CREATE`), it also creates a Deadlock custom lobby and posts the party code. The lobby is publicly visible, not only to its players and spectators.
6. Admin reports the winner and picks the match's MVP, one of the winners. Each winner gets the match's win points and each loser its loss points; the MVP is posted with the result and breaks ties in the ranking. The queue is rebuilt by matches played in the camp, fewest first; among equals, players who were waiting keep their order in front, then the winners, then the losers (blocks with more than two players are shuffled). The latest result can be corrected (**Trocar vencedor**) or reopened while its players are still in the queue; both clear its MVP (after a correction it was on the losing side, so pick one of the new winners). Its MVP can be changed (**Trocar MVP**) for as long as it is the latest result and the camp runs, since it moves no points or queue places.
7. Once a match has been scored, **Entrar na final** starts the camp's finals (see [Finals](#finals)): from then on, every match **Criar partida** makes is played by the top 12 of the ranking (4 in a 2v2 test, 2 in a 1v1 test) instead of the front of the queue, one at a time and as many as wanted.
8. **Encerrar camp**, on Ao vivo once no match is open or on the Camps screen, posts the final ranking: gold / silver / bronze for the top three places, by points, then MVPs, then fewer matches played, then more wins (players equal on all four share a medal). A camp with a match still open can't be ended.

### Check-in

For players who can't stay the whole camp. Pick a text channel as **Canal da fila** on **Configurações**: every camp created afterwards gets a message there with **Entrar na fila** and **Sair da fila**, and the list of who is in, by name only (no category or role). On a camp already running, post it from the **Fila** page (**Postar mensagem da fila**).

- From then on, **Criar partida** only takes queued players who pressed **Entrar na fila**, still by matches played and queue order; so does a refresh bringing players in from the queue, and the finals take the top of the ranking out of who is in. A player who is out keeps their place in the queue, their points and their matches, so when they come back they're picked ahead of everyone who played more.
- Only players on the camp's roster (not removed) can press the buttons; anyone else is told so privately. **Sair da fila** during a match lets the player finish it; they just aren't picked for the next ones.
- Posting the message on a running camp starts everyone out except the players of the open matches, who are in. The bot says so in the camp's channel.
- On **Fila**, players who are out are marked **Fora da fila**, and **Pôr na fila** / **Tirar** puts one in or out for them. **Postar de novo** deletes the message and posts it again (e.g. in a new channel), keeping who is in; **Desligar** deletes it and matches take everyone queued again.
- The message is kept up to date and posted again if deleted; when the camp ends or is cancelled, it says the queue closed and loses its buttons.

### Refresh

A refresh draws new teams, and in a normal match it can swap players with the queue:

- The match's players and the queued ones are lined up by matches played in the camp, fewest first. The fewest take the seats: a match player who played less keeps theirs, and a queued player who played less than a match player takes that player's seat.
- The last seats, among players tied at that count, are drawn at random among them, in the match or in the queue. At most two SS rank a team, as when the match was made.
- Whoever loses their seat goes back to the queue (by matches played, ahead of equals), in the Queue voice channel; whoever comes in goes to their team's channel. The announcement lists both.
- With nobody in the queue who played as few (often in a 24-player camp, where both matches empty it), the refresh re-sorts the same players.
- A finals match only re-sorts its own players, so it stays the top of the ranking.

Example, 30 players: match 3 has the 6 who sat out match 1 (0 matches) and 6 from match 1 (1 match); the other 6 from match 1 wait in the queue. A refresh keeps the 6 who sat out and draws the other 6 seats among the 12 from match 1.

### Finals

**Entrar na final** (on the header, once a match has been scored) puts the camp in its finals, and the bot announces it in the camp's channel. A match still open when it starts plays out as usual. From then on:

- Each match **Criar partida** makes is played by the top 12 of the ranking (the camp's match size): by points, then MVPs, then fewer matches played, then more wins. The ranking is read again for every match, so point adjustments and removed players count. For the last seats, players equal on all four go in this order: whoever played the latest finals match (so the finals keep their players), then the queue's order.
- Its dialog sets what it's worth, like any match. The teams are balanced by points after categories and roles (see [Roles](#roles)); SS and S rank players are not guaranteed a seat, and any who make it are split evenly. The top 12 play even with more than four SS rank among them; the SS are then split as evenly as possible.
- One match at a time, as many as wanted. Cancelling one keeps the camp in the finals.
- The queue message in Discord and the queue on the admin page mark the next match's players with →; the queue's order only breaks ties.
- **Sair da final** goes back to matches from the queue, as long as no finals match is open. Finals matches already played stay finals matches.

**Encerrar camp** posts the final ranking, as always.

### Roles

Each player can have a main role: **Tank/Bruiser**, **Carry** or **Utility/Support**. Admins pick it on **Jogadores** (during signup and while the camp runs). It belongs to the server, not the camp, so a player keeps it in every later camp there. Players without one simply don't count toward any role.

When a match's teams are made (a new match, a refresh, the finals), the bot looks at every way to split the players in half and keeps the best:

1. SS rank split evenly (so with up to four, two a team at most), then S rank, then both together, as always.
2. The fewest roles missing from the teams. With two of each role in the match, both teams get one of each. When a role is short, the gap is shared out: with one tank and one support, each team gets one of them rather than one team getting both.
3. Finals matches only: the closest point totals.
4. Among the splits left, one at random, sides included.

**Iniciar fila** also spreads roles over the camp's teams of 6, after the categories: rarest role first, each player to the team with the fewest of their role, so every team has one of each where the roster allows and every early match starts with at least two of each. After that, roles only decide who goes to which side: who plays comes from matches played and the queue order, and a refresh still draws by matches played; the split then does its best with those players. The admin page shows each player's role on match cards and the queue; Discord lists team members without role or captain tags.

### Categories and captains

Each player of a camp can have a category: **SS rank** (the captains) or **S rank**, or none. Admins set it on **Jogadores**, or with a selection; setting one takes the other away.

- **Iniciar fila** shuffles the roster into the camp's teams, half a match each, in line: 5 teams of 6 in a 30-player camp, 4 in a 24-player one (4 of 1 in a 1v1 test, 2 of 2 in a 2v2 test). SS rank players are split over those teams as evenly as possible, then S rank players, a team with one SS fewer getting an S first; which teams get one more is random: 8 S rank in 30 players makes three teams with 2 and two with 1. Roles are then spread over the same teams (see [Roles](#roles)). The first match takes the first two teams, the second the next two.
- After that, categories give no priority in the queue, so a match can have more S rank players than another, or none. A match takes at most two SS rank a team.
- In a match, the SS rank players are split between the two teams, then the S rank players, then both together, so each count differs by one at most. Roles never override this.
- Every SS rank player on a team is its captain. A team with none has one captain: its S rank player with the most points, or, without S rank either, its highest-points player (ties are random). Captains are chosen when teams are made and again after a refresh. Discord lists them first on each team, without a tag; the admin page and the vote overlay mark them.
- **Iniciar draft** DMs every captain the draft's invite link and the side to take in the lobby; the DM names the team's other captains so they can agree on who picks. Anyone with the invite link can take a slot, so it is never posted in the channel. If a DM fails, the bot mentions that captain, who clicks **Link do capitão** to see it privately. With **Mandar o link do draft por DM aos capitães** off on **Configurações**, nobody is DM'd: captains use that button, which only they can open. Admins can copy both links from the match card on the admin page.

### Selections

A selection is a list of players saved on the server before any camp, each with a category (SS rank, S rank or none) and a main role. Make them on **Elenco**: pick members by name and Discord role, as on **Jogadores**, set each one's category and role (a member added starts with the role they already have on the server), filter by name or role, and save. A selection holds up to 30 players.

- **Novo camp** can fill the roster from a selection right away; during signup, **Jogadores** has **Usar seleção** too. The selection's players join the roster in its order until it's full (a 24-player camp takes the first 24 of a 30-player selection), with their categories. Their roles become their roles on the server. Players already on the roster stay.
- **Salvar este elenco como seleção** on **Jogadores** saves the current roster, with categories and roles, under a new name.
- A selection only fills the roster: changing the camp afterwards doesn't change it, and editing or deleting it doesn't change camps that used it.

### Drafts

Drafts are created on [DeadChaps](https://www.deadchaps.gg/draft) through its [API](https://www.deadchaps.gg/api), with the key in `DEADCHAPS_API_KEY`. The key needs the `drafts.write` scope; DeadChaps hands keys out on its Discord. Without a key, **Iniciar draft** fails and says so: turn the draft tool off on **Configurações** to share draft links by hand.

- Each draft is private. Anyone can watch from the spectator link; the invite link lets whoever has it take a slot on either side.
- Hiddenking is DeadChaps' first team, and each player gets one pick. The rest is per server, on **Configurações** → **Draft** (defaults in brackets):
  - **Tempo por escolha e banimento**: 15 to 90 seconds per turn [30], or none, which DeadChaps caps at 5 minutes a turn with a 10-minute reserve.
  - **Tempo de reserva por time**: extra time each team spends once a turn runs out, from none to 10 minutes [90 seconds, DeadChaps' default].
  - **Bans por time**: 0 (no bans) to 3 [2].
  - **Visualização do draft**: DeadChaps' cinematic or competitive draft page [cinematic].
  - **Mandar o link do draft por DM aos capitães** [on].
- Drafts are always private, so only the captains, through the invite link, can take a slot; the side names stay Hiddenking and Archmother.
- A 1v1 test match drafts as 2v2, DeadChaps' smallest lobby.
- The match card on the admin page also links the draft's OBS overlay (the spectator link plus `/obs`), to add as a 1920×1080 browser source when streaming the draft. **CSS do OBS** copies the source's Custom CSS (`web/src/obs.ts`, the same rules as Haunter's `overlay/draft-overlay.css`): OBS's default, DeadChaps' boxes laid out on the streamer's draft scene (bans in the gold band, greyed out; picks in the bottom panel; the turn timer between the bottom lines), and each hero as its card art (the battered card for bans). A hero missing there keeps DeadChaps' own image.

### Testing with four accounts

On **Camps**, create a **4-1v1** camp (two matches at once) or **4-2v2** (one match). Add your four Discord accounts on **Jogadores**, then **Iniciar fila**.

- **4-1v1:** **Criar partida** twice for two 1v1s. Refresh needs **1 vote from either side**.
- **4-2v2:** **Criar partida** once. Refresh needs **2 votes from either team**.

When the test matches are done, **Entrar na final** makes every new match the top two (1v1) or four (2v2) of the ranking. Keep `ENABLE_CUSTOM_MATCH_CREATE=false` so starting a match does not call the Deadlock API.

## OBS overlays

Pages for an OBS browser source, on a transparent background so only the panels show over the scene (a camera, the game, the camp's art). They update by themselves, from the same live updates as the admin page, and need no login: each server has a secret in its links, on **Overlays**. Anyone with a link sees the overlay, so **Gerar links novos** replaces the secret if one leaks, for every overlay; the old links stop working. The page shows the link with its secret hidden.

- **Votação** (`/overlay/{secret}/votacao`): the refresh vote of each slot's newest match, on a solid card. Both teams with avatars and captains (no category or role tags), who has voted (never how), the Refresh votes of both sides together against the 6 needed (each side's in its color), and the votes to keep the teams. When the vote ends it shows the outcome, the new teams (with who came in from the queue, if the overlay saw the vote open) or the teams kept, and keeps it through the draft, the match and after it, until the next match in that slot. Nothing shows only before the camp's first match, or with no camp running. Suggested source size: 700 × 480, or 700 × 960 for both matches at once; `?partida=1` or `?partida=2` keeps one match's vote.
- **Ranking** (`/overlay/{secret}/ranking`): the top 10 by points, then MVPs, with the bot's places (equal on both share a place). Each row has wins and losses; MVPs aren't shown but still break ties in points, so they set the order. The top corner says Refresher League and how many matches the camp has played. Once the camp ends, its final ranking stays up until another camp starts; before the first result it says the ranking comes after it. Suggested source size: 440 × 700; `?top=15` shows more (up to 30).

- **Câmeras** (`/overlay/{secret}/cameras1` and `cameras2`, one per stream): the commentators' VDO.Ninja cameras that stream picks on **Overlays**, in Haunter's gold frame with each name below, at 1920 × 1080 (the scene's art goes below it in OBS). Both side by side; while only one is live it moves to the middle, and with none the left frame says *aguardando*. A camera has to be gone for 2.5 seconds before it leaves, so a blip doesn't flash. `?debug=1` logs VDO.Ninja's events on screen, `?demo=1` shows colored boxes instead of the cameras. Keys, with the source on Interact: 1 or 2 force that many cameras, A goes back to automatic, D toggles the log. The link carries the room's password, as the VDO.Ninja links do, so keep it off the stream.

- **Nomes no draft** (`/overlay/{secret}/nomes1` and `nomes2`, one per match slot), at 1920 × 1080 above the draft's browser source: the players of the open match in that slot, Hiddenking's on the left and Archmother's on the right, in the dark band between the bans and the picks. They're in alphabetical order, since nobody knows who picks which hero; the font shrinks for six names and a name too long ends in an ellipsis. They update when the teams are drawn again and go away when the match ends. `?demo=1` shows sample names, to line it up in OBS.
- **Pausa e replay** (`/overlay/{secret}/replay1`, `replay2` and `replay3`, one per stream: FARINHAGM, NOKEIMEE and DRK34; DRK34 has no cameras or match slot), at 1920 × 1080: always the league's background with *Já voltamos*, the logo and REFRESHER LEAGUE in the middle. **Pausa** on **Overlays** starts a countdown under its message (minutes and message per stream, ±1 minute, **Tirar pausa**); at zero it blinks until taken off. A clip an admin plays fades in, in a gold frame on the right with a REPLAY tag and the clip's name, while the message, countdown and logo slide to the left column; it plays with its sound (turn on *Control audio via OBS* so it reaches the mixer) at the stream's **Volume** from **Overlays** (0 to 100%, or **Mudo**; a change reaches the overlay at once, even mid-replay) and fades out at its end. Stopped from the page, it fades out at once. A replay that ended before the overlay loaded doesn't play again, and one that started a moment before joins where the other stream is.

The party code and draft links are never on an overlay. `overlay/` has Haunter's original local version of the cameras overlay and its art.

## Replay clips

Replays are stored in a private Cloudflare R2 bucket. The admin page uploads a clip straight from the browser to the bucket and the OBS overlays play it straight from there, both with links the server signs (`crates/core/src/r2.rs`, AWS Signature V4) that expire: an hour to upload, 12 hours to play. Videos never go through the server or Railway.

- Variables: `R2_ACCOUNT_ID`, `R2_BUCKET`, and an R2 API token's `R2_ACCESS_KEY_ID` and `R2_SECRET_ACCESS_KEY` with **Object Read & Write** on that bucket only. Without all four, replays are off and **Overlays** says so.
- The bucket's CORS policy (R2 → bucket → Settings → CORS Policy) must let the admin page upload:

  ```json
  [{ "AllowedOrigins": ["https://bot.refresherleague.com.br"], "AllowedMethods": ["PUT", "GET", "HEAD"], "AllowedHeaders": ["Content-Type"], "MaxAgeSeconds": 3600 }]
  ```

- The bucket needs no public access or custom domain. R2 doesn't charge for downloads; storage beyond its free 10 GB is $0.015 per GB a month.
- The demo uses a real bucket when the `R2_*` variables are set; uploading from it needs `http://127.0.0.1:8090` in the CORS policy too.

## Public site

The league's public site ([refresherleague.com.br](https://refresherleague.com.br/)) lives in `site/` and is served by the bot, replacing the old Hostinger copy and its PHP staff panel. Its pages and assets are static files. Its data comes from the camp published on the admin page's **Site** tab:

- **Ranking:** the camp's players by points, then MVPs, with their wins and matches, named as in Discord.
- **Match history:** the camp's finished matches that have their Deadlock [scoreboard](#match-scoreboards), oldest first, under the day they started: Dia 1 is the first date (in Brasília time) with a match, Dia 2 the next date with one, and so on, and the finals under Final, each counted from 1: heroes, K/D/A, souls, damage, objective damage, healing and final items. Players show their Discord name if their Steam account is linked, else their Steam name. The MVP is the admin's pick. Heroes and items the site has no icon for use the Deadlock API's.
- **Replays:** the server's [replay clips](#replay-clips) named with their match's number: `3`, `Replay 3`, `Highlight Partida 3` or `Partida 3 - name` (the name is optional), with `Dia 1 - ` or `Dia 2 - ` before it to say the day; without it, clips uploaded before noon of 29/11 (Brasília) are day 1's. Clips with any other name aren't on the site. `/replays/{clip_id}` sends the browser to the video with a link signed for 12 hours.
- **Info cards:** what admins typed on the Site tab for that camp.

The pages load them as `info.js`, `jogadores.js`, `partida.js` and `replays.js` (`window.INFO`, `window.JOGADORES`, `window.PARTIDAS`, `window.REPLAYS`); the same data is JSON at `/api/info`, `/api/ranking`, `/api/matches` and `/api/replays`, open to any domain. Browsers re-check all of it on every visit, so changes show up on the next page load.

- It's always at `{WEB_PUBLIC_URL}/site/`, so it can be checked before its domain points here. Each domain in `SITE_HOSTS` shows it at its root and nothing of the admin page.
- `SITE_GUILD_ID` is the server whose admins see the **Site** tab and pick the camp it shows.
- While `SITE_LOCK=user:password` is set, the whole site asks for that login, like the old test server's `.htaccess`, until an admin opens it with **Liberar o site** on the **Site** tab (kept in the database, so a restart keeps it open; **Bloquear de novo** locks it again). Removing `SITE_LOCK` also opens the site.
- The footer's **Staff** link (`/staff/`) opens the admin page's Site tab.

To move the domain here: add `refresherleague.com.br` (and `www.`, if used) as custom domains on the Railway service, create the DNS records Railway shows at the domain's DNS host (Hostinger), and set `SITE_HOSTS=refresherleague.com.br,www.refresherleague.com.br`.

## Match scoreboards

When a match ends, the bot fetches its scoreboard from the [Deadlock API](https://api.deadlock-api.com/docs) for the public site's match history, and shows it on the match's page in **Partidas**.

- **With the bot's lobby** (**Criar o lobby ao iniciar a partida** on): the bot turns the lobby's party into the Deadlock match ID, trying every 2 minutes for 12 minutes, then waits for the match's data. Valve publishes it a few minutes after the game, so the bot tries over about two hours, more often at first.
- **Without it**, or if the party never turns into a match: the match's page asks for the **ID da partida**, from the Deadlock match history or the end-of-match screen. The bot looks it up within seconds, and giving an ID again retries a lookup that failed or replaces a wrong one.
- **From the replay**, when the API won't give the match's data (custom matches are sometimes restricted): download the match's `.dem` and convert it on your computer with `cargo run --release -p refresher-dem-stats -- 145228309.dem`. It reads the replay's last tick in under a second and writes `145228309.json` next to it, a few KB with the winner, the length and per player the Steam account, team, hero, K/D/A, souls, damage, objective damage, healing and the items held at the end. The match ID comes from the file name, or `--match-id`; `--out` picks another file. On the match's page, **Enviar arquivo da demo** sends that `.json`, and the bot builds the scoreboard from it within seconds, naming heroes and items from the API's catalog; the page tags it **da demo**. The replay doesn't say when the match was played, so the scoreboard takes the match's own time. Giving an ID afterwards goes back to the API. Demos recorded before the September 29, 2026 update need the converter's `boon-deadlock` at 0.10 or earlier.
- **Steam accounts:** the scoreboard lists players by Steam account. On the match's page, pick which player of that side played on each account; the link holds for every later match on the server. When all but one of a team are linked (always, in a 1v1), the bot links the last one itself.
- **Rate limits:** only tries that let the API ask Steam for the match count against a tight limit: 3 an hour per IP without `DEADLOCK_API_KEY`, 300 with one. The other tries read the API's own store, which allows about 100 a second. So the bot asks Steam no sooner than 5 minutes after the match ended (Valve hasn't published it before) and, without a key, at most every 15 minutes per match and twice an hour across all matches, leaving one spare. A try due to ask Steam when the hour's two are spent still reads the store, and if the match isn't there it doesn't count: it comes back when a lookup frees up. With a key, every try from 5 minutes asks Steam (up to 250 an hour).

The healing column is `player_healing` from the API, which can differ from the in-game scoreboard; every other column matches it.

## Voice channels

Pick each server's voice channels on **Configurações** (the `*_VOICE_CHANNEL_ID` values in `.env` are the defaults for servers that never saved). They are used to move players who are already in voice. Left on *Automático*, or if the picked channel was deleted, the bot looks up (or creates) channels named `Queue`, `Match 1 Hiddenking`, `Match 1 Archmother`, `Match 2 Hiddenking` and `Match 2 Archmother`.

Players are moved into their team channels when their match is created, so each team can talk over the refresh vote. A refresh moves the new teams, sends whoever lost their seat back to Queue, and brings whoever came in from the queue to their team. Starting the draft puts anyone out of place back in their team channel. While the match is open, a player who joins voice or switches channels is moved to their team automatically. After a winner they return to Queue.

## Persistence

Every queue change, vote, draft, lobby start and result is written to SQLite in a transaction. Restarting the bot reloads signup and running camps, including who is queued and who is in each match. If a Discord message was deleted, the bot posts it again without resetting anything.

## Honest in-game gap

The Deadlock API cannot seat Discord users onto Hiddenking / Archmother. After the code is posted, players join the Steam lobby and pick heroes themselves.

## Development

A Cargo workspace. `cargo run` at the root starts the app crate, which builds the `refresher-discord-bot` binary; `cargo test --workspace` runs every crate's tests.

| Path | What lives there |
| --- | --- |
| `crates/core` | Camp rules and storage with no Discord code: config, SQLite access (`db.rs`), queue and team splits (`queue.rs`), the draft and Deadlock lobby APIs, and the `BotLink` interface the web side uses. |
| `crates/bot` | The Discord side: the shared admin actions (`actions.rs`), message embeds and syncing, voice moves, the players' buttons, and the `BotLink` implementation. |
| `crates/web` | The admin page backend (axum): Discord login, sessions, the camp API, and serving the built page. |
| `web/` | The admin page: React + Vite + TypeScript. |
| `site/` | The public league site: static pages and assets. The bot builds its data scripts (`crates/web/src/site.rs`). |
| `crates/app` | `main.rs`: loads `.env`, opens the database, and runs the bot and the web server together. |
| `migrations/` | SQLite migrations, applied on startup. Kept byte-exact in git (see `.gitattributes`): sqlx refuses to start if an applied migration changes. |
| `assets/` | The bot logo. |

### Working on the page

- **Without Discord:** `cargo run -p refresher-web --example demo --features demo` starts a made-up camp at `http://127.0.0.1:8090`. Open `/demo/login` to sign in as a test admin. Actions change only the in-memory camp; nothing touches Discord or `data/camps.db`. `POST /demo/discord-vote` casts a missing refresh vote as a player in Discord would, to watch the page update by itself.
- **With hot reload:** run the bot (or the demo) and, in `web/`, `npm run dev`. Vite serves the page on `http://localhost:5173` and forwards `/api` and `/auth` to port 8080 (`API_TARGET=http://127.0.0.1:8090 npm run dev` for the demo). To sign in through Discord on 5173, set `WEB_PUBLIC_URL=http://localhost:5173` and add `http://localhost:5173/auth/callback` to the app's redirects.
- `npm run typecheck` checks the TypeScript.
- The OBS overlays are a second page (`web/overlay.html`, `web/src/overlay/`). In the demo, copy a link from **Overlays**; `npm run dev` serves `/overlay/...` too.

Player names come from the bot: it looks members up on Discord (server nickname, then display name) and keeps them for 10 minutes.

### API

Discord IDs are sent as strings, since they don't fit in a JavaScript number. Every endpoint except login and the overlays' needs a session and only covers servers the admin manages. The overlays' endpoints take the server's overlay secret instead.

| Endpoint | Returns |
| --- | --- |
| `GET /auth/login`, `GET /auth/callback`, `POST /auth/logout` | Discord sign-in and sign-out. |
| `GET /api/me` | The signed-in user and the servers they can manage. |
| `GET /api/guilds/{guild_id}/camps` | That server's camps, newest first. |
| `POST /api/guilds/{guild_id}/camps` | Opens signup for a new camp: `{"channel_id": "…", "size": "24"}` (`24`, `30`, `4-1v1`, `4-2v2`), with an optional `preset_id` to fill the roster from a selection. |
| `GET /api/guilds/{guild_id}/presets`, `POST` to create | The server's selections (`presets`: `id`, `name`, `updated_at` and `players`, each with `user_id`, `rank` (`s`, `ss` or `null`) and `role`), and `roles`, every member's main role on the server. `POST` takes `{"name": "…", "players": [...]}`; a bad name, more than 30 players, or an unknown rank or role is a 400. Every call answers with the list. |
| `PUT /api/guilds/{guild_id}/presets/{id}`, `DELETE` | Replaces a selection with the same body, or deletes it. |
| `GET /api/guilds/{guild_id}/channels` | The server's text channels. |
| `GET /api/guilds/{guild_id}/members` | `members`: every member of the server except bots, each with the IDs of their Discord `roles`; `roles`: the server's roles, highest first, without @everyone and bot roles. Needs the Server Members Intent; without it, a 409 that says so. |
| `GET /api/guilds/{guild_id}/overlays`, `POST` to replace | The server's OBS overlay links (`vote_url`, `ranking_url`, `camera_urls` for streams 1 and 2, `replay_urls` for streams 1 to 3, and `names_urls` for match slots 1 and 2), made on first use. `POST` makes new ones; the old ones stop working. |
| `GET /api/guilds/{guild_id}/cameras`, `PUT` to save | The commentators' cameras: `room`, `password`, `sources` (`id`, the VDO.Ninja ID, and `name`) and `streams`, two of them, each with a `label` and the `left` and `right` source IDs (or `null`). Saving cleans IDs and the room up as VDO.Ninja writes them and refuses (400) an ID used twice, a stream showing a camera not on the list, or the same camera on both sides. |
| `GET /api/overlay/{secret}/votes` | No session. The refresh votes of the server's camp, from each match's creation until its draft starts: `state` (`open`, then `refreshed` or `kept`), `needed`, `refresh` (both sides together), `keep`, `voted`, `total`, and per team its Refresh votes and players (name, avatar, captain, S rank, SS rank, role, whether they voted). A wrong or replaced secret is a 404. |
| `GET /api/overlay/{secret}/ranking` | No session. The ranking of the server's active camp, else its latest one: `match_count`, `ended`, and per player best first `place`, `points`, `mvps`, `wins`, `played`, `moved` (places moved with the latest result, `null` before a second one), `scored_last` (got points from it) and `last_points`, with name and avatar. |
| `GET /api/guilds/{guild_id}/clips` | The replay clips (`enabled` is false without the `R2_*` variables): each with `title`, `content_type`, `size_bytes`, `duration_ms`, `created_at` and a signed `url` to preview it, and what each stream plays (`playing`: `stream`, `play_id`, `clip_id`, `title`, `duration_ms`, `elapsed_ms`). |
| `POST /api/guilds/{guild_id}/clips` | Body: `title`, `content_type` (`video/mp4` or `video/webm`) and `size_bytes` (up to 1 GB). Returns `clip_id` and `upload_url`, a signed link the browser `PUT`s the file to (for an hour, with the same `Content-Type`). |
| `POST /api/guilds/{guild_id}/clips/{clip_id}/ready` | Body: `duration_ms`. After the upload: the server checks the file is in the bucket and lists the clip. |
| `POST /api/guilds/{guild_id}/clips/{clip_id}/play` | Body: `streams`, any of 1, 2 and 3 (e.g. `[3]` or `[1, 2, 3]`). Plays the clip on those replay overlays now. |
| `POST /api/guilds/{guild_id}/replay/stop` | Body: `streams`. Takes the replay off those overlays. |
| `POST /api/guilds/{guild_id}/clips/{clip_id}/delete` | Deletes the clip and its file; a stream playing it stops. |
| `GET /api/guilds/{guild_id}/volume` | How loud each stream's pause and replay overlay plays: `volumes`, each `stream` and `volume` (0 to 100, 100 until set). |
| `POST /api/guilds/{guild_id}/volume` | Body: `streams` and `volume` (0 to 100). Open overlays change it at once. |
| `GET /api/overlay/{secret}/names/{slot}` | No session. The open match in slot 1 or 2: `match_id` (`null` while the slot is free) and `teams`, Hiddenking then Archmother, each with its `side` and the players' `names` in alphabetical order. |
| `GET /api/overlay/{secret}/replay/{stream}` | No session. Stream 1's, 2's or 3's last replay (`playing`, or `null` once stopped): `play_id`, `title`, a signed `url`, `duration_ms` and `elapsed_ms` by the server's clock; and its `volume`. |
| `GET /api/overlay/{secret}/cameras/{stream}` | No session. Stream 1's or 2's cameras for its overlay: `room`, `password` and `cameras` (`id`, `name`), left then right. |
| `GET /api/overlay/{secret}/events` | No session. The same `change` events as below, for the overlay's server. |
| `GET /api/guilds/{guild_id}/events` | Live updates as server-sent events: a `change` event each time the server's camp changes (admin actions, Discord buttons, the Queue voice channel), and a keep-alive comment every 15 seconds. |
| `GET /api/guilds/{guild_id}/settings` | The server's settings, whether they were saved, its voice and text channels, and the draft timers and reserves allowed and the most bans. |
| `PUT /api/guilds/{guild_id}/settings` | Saves them: the five `*_voice_id` (a voice channel ID or `null` for automatic), `create_lobby`, `server_region`, `use_draft_tool` (default `true`), `draft_timer_seconds`, `draft_reserve_seconds` (default 90), `draft_bans_per_team` (0 to 3, default 2), `draft_view` (`cinematic` or `competitive`, default `cinematic`), `dm_captains` (default `true`) and `checkin_channel_id` (a text channel ID, or `null` for no check-in). A channel from another server, an unlisted timer or reserve, too many bans or an unknown view is a 400. |
| `GET /api/camps/{camp_id}` | Roster with names, points, wins and matches played, queue and who goes next (`up_next`: in the finals, the top of the ranking), whether the camp is in its `finals`, open matches with teams, votes and draft links, recent results, and Discord links. With check-in, `checkin` (its channel and message link) and each player's `checked_in`; `checkin_channel_id` is the server's check-in channel. |
| `GET /api/camps/{camp_id}/site`, `PUT` to save | The site server's camps only. `published`, the site's `url`, `info` (`data`, `formato`, `premiacao`, `times`, each `pt`/`en`/`es`), `finished_matches` and how many have `scoreboards`. `PUT` takes `{"info": …}` and returns it cleaned: empty cards become "A definir"/"TBD"/"Por definir". |
| `POST /api/camps/{camp_id}/site/publish` | Makes the camp the one the public site shows. |
| `PUT /api/camps/{camp_id}/site/lock` | `{"locked": false}` opens the whole site to everyone, `true` asks for the `SITE_LOCK` login again; returns the site like `GET …/site`, whose `lock_configured` and `locked` say whether `SITE_LOCK` is set and whether the site asks for it now. Without `SITE_LOCK`, a 409. |
| `GET /api/matches/{match_id}/stats` | The match's Deadlock scoreboard lookup: `status` (`pending`, `needs_id`, `ready`, `failed`, or `none` before it ends), `deadlock_match_id`, `attempts`, `next_attempt_at`, `error`, `from_demo` (the data came from an uploaded replay), and once ready the `scoreboard` (`duration_s`, `winner_side`, and per player the Steam `account_id` and name, `side`, hero, K/D/A, souls and the linked `user_id`). |
| `PUT /api/matches/{match_id}/stats` | `{"deadlock_match_id": "139086680"}`: looks the finished match up by that ID; the same ID again retries. Not a number is a 400; a match still open is a 409. |
| `POST /api/matches/{match_id}/stats/demo` | Body: the `.json` `dem-stats` writes from the match's replay (the API's metadata shape: `match_info` with `match_id`, `duration_s`, `winning_team` and `players`). The bot builds the scoreboard from it; the stats then say `from_demo`. A file without a winner, players or teams is a 400; a match still open is a 409. |
| `PUT /api/guilds/{guild_id}/deadlock-accounts/{account_id}` | `{"user_id": "…"}` links the Steam account to that member for the server's scoreboards; `null` unlinks it. |
| `GET /api/info`, `/api/ranking`, `/api/matches` (site domains, or `/site/api/…`) | No session, any origin. The public site's data for the published camp: the info cards; the ranking (`posicao`, `nome`, `pontos`, `mvps`, `vitorias`, `partidas`, `avatar`); the match history (`partidas`, oldest first, each with its `dia` (1 for the first Brasília date with a match, 2 for the next…) and whether it's a `final`, and `itens`), in the shapes `info.js`, `jogadores.js` and `partida.js` give the pages. |
| `GET /api/camps/{camp_id}/matches` | Every match of the camp: open ones by slot, then finished ones newest first with their number. |
| `GET /api/matches/{match_id}` | One match, finished or not. |
| `POST /api/camps/{camp_id}/actions` | Runs an admin action and returns the camp afterwards. Body: `{"type": "create_match"}` (in the finals, the top of the ranking plays), with optional `"win_points"` and `"loss_points"` (0 to 10; 1 and 0 when left out) and `"slot"` (1 or 2; the first free one when left out, refused if taken), or `enter_finals` / `leave_finals`, or `close_vote` / `refresh_teams` / `start_draft` / `start_match` / `correct_winner` / `reopen_match` / `cancel_match` with `"match_id"`, or `report_winner` with `"match_id"`, `"side"` (`hiddenking` / `archmother`) and `"mvp_user_id"` (one of the winners), or `change_mvp` with `"match_id"` and `"user_id"` (one of the winners); for the roster, `add_players` (`"user_ids"`; while the camp runs, to the end of the queue), `remove_player` and `restore_player` (`"user_id"`; removing before the queue starts takes the player off the roster, afterwards out of the queue and new matches), `set_s_rank` (`"user_id"`, `"s_rank"`) and `set_ss_rank` (`"user_id"`, `"ss_rank"`), each taking the other away, `apply_preset` (`"preset_id"`, during signup), `set_role` (`"user_id"`, `"role"`: `tank` / `carry` / `support`, or `null` to clear it); `adjust_points` with `"user_id"` and `"delta"` (negative takes points); `reorder_queue` with the whole queue in its new order (`"user_ids"`), `remind_voters` with `"match_id"`; for the [check-in](#check-in), `post_checkin`, `stop_checkin` and `set_checked_in` (`"user_id"`, `"checked_in"`); and `start_queue`, `cancel_camp`, `resume_camp`, `end_camp`. A refusal (e.g. a draft before the vote ended) is a 409 with the bot's message. |
