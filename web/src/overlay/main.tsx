import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';

import { CamerasOverlay } from './CamerasOverlay';
import { overlayPath } from './data';
import { NamesOverlay } from './NamesOverlay';
import { RankingOverlay } from './RankingOverlay';
import { ReplayOverlay } from './ReplayOverlay';
import { VoteOverlay } from './VoteOverlay';
import './overlay.css';

// `/overlay/{secret}/votacao` (optionally `?partida=1` for one match's vote),
// `/overlay/{secret}/ranking` (optionally `?top=15`, 10 by default), and
// `/overlay/{secret}/cameras1` and `cameras2`, one per stream (optionally `?debug=1` or `?demo=1`),
// `/overlay/{secret}/replay1`, `replay2` and `replay3`, the pause and replays per stream,
// and `/overlay/{secret}/nomes1` and `nomes2`, the players' names over the draft per match slot (optionally `?demo=1`).
const path = overlayPath();
const query = new URLSearchParams(window.location.search);
const slot = Number(query.get('partida')) || null;
const top = Math.min(Math.max(Number(query.get('top')) || 10, 1), 30);
const flag = (name: string) => query.has(name) && query.get(name) !== '0';
const cameraStream = /^cameras([12])$/.exec(path?.overlay ?? '');
const replayStream = /^replay([123])$/.exec(path?.overlay ?? '');
const namesSlot = /^nomes([12])$/.exec(path?.overlay ?? '');

function Overlay() {
  if (path?.overlay === 'votacao') return <VoteOverlay token={path.token} slot={slot} />;
  if (path?.overlay === 'ranking') return <RankingOverlay token={path.token} top={top} />;
  if (path && cameraStream) {
    return <CamerasOverlay token={path.token} stream={Number(cameraStream[1])} debug={flag('debug')} demo={flag('demo')} />;
  }
  if (path && replayStream) return <ReplayOverlay token={path.token} stream={Number(replayStream[1])} />;
  if (path && namesSlot) return <NamesOverlay token={path.token} slot={Number(namesSlot[1])} demo={flag('demo')} />;
  return null;
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <Overlay />
  </StrictMode>,
);
