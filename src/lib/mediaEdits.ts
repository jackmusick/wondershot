/** Output actions must consume rendered media, never an editable draft. */
type Prepare = () => Promise<string>;
type Invoke = <T>(command: string, args?: Record<string, unknown>) => Promise<T>;
const editors = new Map<string, Prepare>();
const pending = new Map<string, Promise<unknown>>();

export function registerMediaEditor(path: string, prepare: Prepare): () => void {
  editors.set(path, prepare);
  return () => { if (editors.get(path) === prepare) editors.delete(path); };
}

export function waitForMediaSave(path: string): Promise<unknown> {
  return pending.get(path) ?? Promise.resolve();
}

export function trackMediaSave(path: string, save: Promise<unknown>): void {
  pending.set(path, save);
  // Keep failures registered so an output action fails instead of leaking the
  // original. A successful retry replaces the failed promise.
  void save.then(() => { if (pending.get(path) === save) pending.delete(path); }, () => {});
}

export type VideoRedaction = { x: number; y: number; w: number; h: number; start: number; end: number; blur?: number };
export function loadVideoDraft(path: string): VideoRedaction[] {
  if (typeof localStorage === 'undefined') return [];
  const saved = JSON.parse(localStorage.getItem(`wondershot-video-blurs:${path}`) ?? '[]');
  if (!Array.isArray(saved)) throw new Error('Invalid video blur draft');
  if (!saved.every(r => r && ['x','y','w','h','start','end'].every(k => Number.isFinite(r[k])) && r.w > 0 && r.h > 0 && r.start >= 0 && r.end > r.start && (r.blur == null || (Number.isFinite(r.blur) && r.blur >= 1 && r.blur <= 60)))) {
    throw new Error('Invalid video blur draft');
  }
  return saved;
}

// Serialize writes for a capture so a stale drag event cannot win over a later edit.
const draftWrites = new Map<string, Promise<void>>();
export function saveVideoDraft(path: string, redactions: VideoRedaction[], onlyIfMissing: boolean, invoke: Invoke): Promise<void> {
  const previous = draftWrites.get(path) ?? Promise.resolve();
  const draft = {
    version: 1,
    blur: 30,
    redactions: redactions.map(r => ({
      ...r, x: Math.round(r.x), y: Math.round(r.y),
      w: Math.max(1, Math.round(r.w)), h: Math.max(1, Math.round(r.h)),
    })),
  };
  const save = previous.catch(() => {}).then(() => invoke<void>('migrate_video_draft', { path, draft, onlyIfMissing }));
  draftWrites.set(path, save);
  void save.then(() => {
    if (draftWrites.get(path) === save) draftWrites.delete(path);
  }, () => {
    if (draftWrites.get(path) === save) draftWrites.delete(path);
  });
  return save;
}

// Copy existing WebView blur drafts to the capture library for the native host.
export async function migrateVideoDrafts(invoke: Invoke): Promise<void> {
  if (typeof localStorage === 'undefined') return;
  const prefix = 'wondershot-video-blurs:';
  for (let index = 0; index < localStorage.length; index++) {
    const key = localStorage.key(index);
    if (!key?.startsWith(prefix)) continue;
    const path = key.slice(prefix.length);
    try {
      const redactions = loadVideoDraft(path);
      if (redactions.length) await saveVideoDraft(path, redactions, true, invoke);
    } catch (error) {
      // An inaccessible capture may be on a disconnected drive. Keep its original draft.
      console.warn('Could not migrate a video draft', error);
    }
  }
}

const videoRenders = new Map<string, { key: string; result: Promise<string> }>();
export async function renderVideoDraft(path: string, redactions: VideoRedaction[], blur: number, invoke: Invoke): Promise<string> {
  if (!redactions.length) return path;
  const snapshot = redactions.map(r => ({ ...r }));
  const key = JSON.stringify([snapshot, blur]);
  let render = videoRenders.get(path);
  if (!render || render.key !== key) {
    const previous = render?.result ?? Promise.resolve();
    const result = previous.catch(() => {}).then(() => invoke<string>('apply_blur', { path, redactions: snapshot, blur }));
    render = { key, result };
    videoRenders.set(path, render);
    void result.catch(() => { if (videoRenders.get(path)?.result === result) videoRenders.delete(path); });
  }
  return render.result;
}

export async function prepareMediaOutput(path: string, invoke: Invoke): Promise<string> {
  const editor = editors.get(path);
  if (editor) return editor();
  await pending.get(path);
  if (/\.(mp4|m4v|mov|mkv|avi|webm)$/i.test(path)) {
    return renderVideoDraft(path, loadVideoDraft(path), 30, invoke);
  }
  return path;
}
