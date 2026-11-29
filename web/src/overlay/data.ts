import { useEffect, useState } from 'react';

import type { Role, Side } from '../api';

/** What the stream sees of a player: whether they voted, never how. */
export interface OverlayPlayer {
  user_id: string;
  name: string;
  avatar_url: string | null;
  captain: boolean;
  s_rank: boolean;
  ss_rank: boolean;
  role: Role | null;
  voted: boolean;
}

export interface OverlayTeam {
  side: Side;
  /** The side's Refresh votes. */
  refresh: number;
  /** Captains first, then by role. */
  players: OverlayPlayer[];
}

/** A match's refresh vote: open, or how it ended, until a newer match takes its slot. */
export interface OverlayVote {
  match_id: string;
  slot: number;
  is_final: boolean;
  /** `open` while players vote, then `refreshed` (new teams) or `kept`. */
  state: 'open' | 'refreshed' | 'kept';
  /** Refresh votes one side needs for new teams. */
  /** Refresh votes, from either side, that bring new teams. */
  needed: number;
  /** Refresh votes so far, both sides together. */
  refresh: number;
  keep: number;
  voted: number;
  total: number;
  /** Hiddenking, then Archmother. */
  teams: OverlayTeam[];
}

/** The secret and the overlay from the page's path: `/overlay/{secret}/{overlay}`. */
export function overlayPath(): { token: string; overlay: string } | null {
  const match = /^\/overlay\/([0-9a-f]+)\/([a-z0-9]+)\/?$/.exec(window.location.pathname);
  return match ? { token: match[1], overlay: match[2] } : null;
}

/** A player in the ranking overlay. */
export interface OverlayRank {
  user_id: string;
  name: string;
  avatar_url: string | null;
  /** 1 is gold. Points first, then MVPs; equal on both shares the place. */
  place: number;
  points: number;
  mvps: number;
  wins: number;
  played: number;
  /** Places moved with the latest result, up positive; `null` until there's an earlier one. */
  moved: number | null;
  /** Got points from the latest result. */
  scored_last: boolean;
  /** The points the latest result gave: the match's win or loss points. */
  last_points: number;
}

export interface OverlayRanking {
  camp_id: string | null;
  /** Finished matches. */
  match_count: number;
  /** The camp ended: its final ranking. */
  ended: boolean;
  /** Best first. */
  players: OverlayRank[];
}

/**
 * `/api/overlay/{secret}/{endpoint}`, reloaded whenever the server's camp changes (the same live
 * updates as the admin page) and every 30 seconds in case the stream drops unnoticed. `null`
 * until the first load; a failed load keeps what's on screen.
 */
function useOverlayData<T>(token: string, endpoint: string): T | null {
  const [data, setData] = useState<T | null>(null);

  useEffect(() => {
    let cancelled = false;
    let latest = 0;
    const load = async () => {
      const ticket = ++latest;
      try {
        const response = await fetch(`/api/overlay/${token}/${endpoint}`);
        if (!response.ok) throw new Error(`Erro ${response.status}`);
        const body = (await response.json()) as T;
        if (!cancelled && ticket === latest) setData(body);
      } catch (error) {
        // A wrong or replaced link, or the server restarting.
        console.warn(`overlay: could not load ${endpoint}`, error);
      }
    };
    const source = new EventSource(`/api/overlay/${token}/events`);
    source.onopen = () => void load();
    source.addEventListener('change', () => void load());
    const timer = window.setInterval(() => void load(), 30_000);
    void load();
    return () => {
      cancelled = true;
      source.close();
      window.clearInterval(timer);
    };
  }, [token, endpoint]);

  return data;
}

/** The camp's refresh votes: each slot's newest match, open or finished. */
export function useVotes(token: string): OverlayVote[] | null {
  return useOverlayData<{ votes: OverlayVote[] }>(token, 'votes')?.votes ?? null;
}

/** A commentator's VDO.Ninja camera: the ID they push and the name shown under it. */
export interface OverlayCamera {
  id: string;
  name: string;
}

/** One stream's cameras, left then right, and the room they're in. */
export interface OverlayCameras {
  room: string;
  password: string;
  cameras: OverlayCamera[];
}

/** Stream `stream`'s cameras (1 or 2), as admins pick them on the Overlays page. */
export function useCameras(token: string, stream: number): OverlayCameras | null {
  return useOverlayData<OverlayCameras>(token, `cameras/${stream}`);
}

/** The replay a stream was last told to play. */
export interface OverlayPlay {
  /** New each time an admin presses play, even for the same clip. */
  play_id: string;
  title: string;
  /** Signed anew on every load, so the play's first one is kept. */
  url: string;
  duration_ms: number | null;
  /** Since it was started, by the server's clock. */
  elapsed_ms: number;
}

/** The pause screen: a countdown under a message, while an admin has it on. */
export interface OverlayPause {
  message: string;
  duration_ms: number;
  /** Left when the server answered; 0 once it ran out. */
  remaining_ms: number;
}

export interface OverlayReplay {
  /** `null` once an admin stops it. */
  playing: OverlayPlay | null;
  /** `null` while the stream isn't on a break. */
  pause: OverlayPause | null;
  /** How loud the overlay plays its sound, from 0 to 100, as set on the Overlays page. */
  volume: number;
}

/** Stream `stream`'s replay overlay (1, 2 or 3): its replay and its pause screen. */
export function useReplay(token: string, stream: number): OverlayReplay | null {
  return useOverlayData<OverlayReplay>(token, `replay/${stream}`);
}

/** A match's players for the names over the draft scene. */
export interface OverlayNames {
  /** `null` (and no teams) while the slot has no open match. */
  match_id: string | null;
  /** Hiddenking, then Archmother; each in alphabetical order. */
  teams: { side: Side; names: string[] }[];
}

/** The players of the match in slot `slot` (1 or 2). */
export function useNames(token: string, slot: number): OverlayNames | null {
  return useOverlayData<OverlayNames>(token, `names/${slot}`);
}

/** The camp's ranking; after a camp ends, its final ranking until another starts. */
export function useRanking(token: string): OverlayRanking | null {
  return useOverlayData<OverlayRanking>(token, 'ranking');
}
