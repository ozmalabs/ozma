// Only SetupViewer picture events enter this history. No prompt, access grant,
// session preparation, route check or preview can add a viewed computer.
type Picture = { session: string; sourceId: string }
export type ViewHistory = { live: Picture[]; recent: string[] }
export const emptyHistory: ViewHistory = { live: [], recent: [] }

export function pictureEvent(state: ViewHistory, frame: Picture, ready: boolean): ViewHistory {
  const live = state.live.filter(item => item.session !== frame.session)
  if (!ready) return { live, recent: state.recent }
  return {
    live: [...live, frame],
    recent: [frame.sourceId, ...state.recent.filter(id => id !== frame.sourceId)].slice(0, 2),
  }
}

export function viewingContext(state: ViewHistory, session: string | undefined, replacing: boolean) {
  if (replacing || state.live.length > 1) return {}
  const pictureId = state.live.find(frame => frame.session === session)?.sourceId
  const previousId = state.recent.find(id => id !== pictureId)
  return { pictureId, previousId }
}
