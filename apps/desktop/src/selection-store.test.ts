import { describe, expect, it } from "vitest";
import { loadTrackSelection, saveTrackSelection } from "./selection-store";

function memoryStorage() {
  const values = new Map<string, string>();
  return {
    values,
    storage: {
      getItem: (key: string) => values.get(key) ?? null,
      setItem: (key: string, value: string) => values.set(key, value),
      removeItem: (key: string) => values.delete(key),
    } as unknown as Storage,
  };
}

describe("track selection storage", () => {
  it("persists choices by a hash of the URL without query secrets", async () => {
    const { storage, values } = memoryStorage();
    const firstUrl = "https://media.example/video.m3u8?token=secret-one";
    await saveTrackSelection(firstUrl, ["video-1", "audio-1"], storage);
    expect(await loadTrackSelection("https://media.example/video.m3u8?token=secret-two", storage)).toEqual([
      "video-1",
      "audio-1",
    ]);
    expect([...values.keys()].join(" ")).not.toContain("secret-one");
    expect([...values.keys()].join(" ")).not.toContain("secret-two");
    expect([...values.values()].join(" ")).not.toContain("secret-one");
  });

  it("rejects malformed or unsafe stored IDs", async () => {
    const { storage } = memoryStorage();
    await saveTrackSelection("https://media.example/video.m3u8", ["video-1", "<script>"], storage);
    expect(await loadTrackSelection("https://media.example/video.m3u8", storage)).toBeUndefined();
  });
});

