const PREFIX = "pasta.track-selection.v1.";
const SAFE_TRACK_ID = /^[a-zA-Z0-9:_-]{1,128}$/;

async function selectionKey(sourceUrl: string): Promise<string> {
  const parsed = new URL(sourceUrl);
  parsed.search = "";
  parsed.hash = "";
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(parsed.toString()));
  return Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, "0")).join("");
}

export async function loadTrackSelection(
  sourceUrl: string,
  storage: Storage = localStorage,
): Promise<string[] | undefined> {
  const key = `${PREFIX}${await selectionKey(sourceUrl)}`;
  const raw = storage.getItem(key);
  if (raw === null) return undefined;
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed) || parsed.some((id) => typeof id !== "string" || !SAFE_TRACK_ID.test(id))) {
      storage.removeItem(key);
      return undefined;
    }
    return parsed;
  } catch {
    storage.removeItem(key);
    return undefined;
  }
}

export async function saveTrackSelection(
  sourceUrl: string,
  trackIds: string[],
  storage: Storage = localStorage,
): Promise<void> {
  if (trackIds.length > 128 || trackIds.some((id) => !SAFE_TRACK_ID.test(id))) return;
  const key = `${PREFIX}${await selectionKey(sourceUrl)}`;
  storage.setItem(key, JSON.stringify([...new Set(trackIds)]));
}

