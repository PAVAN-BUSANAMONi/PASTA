import { describe, expect, it } from "vitest";
import { canCreateJob, formatTrackDetails } from "./presentation";
import type { Track } from "./types";

describe("manifest presentation policy", () => {
  it("allows job creation only for clear media", () => {
    expect(canCreateJob("clear")).toBe(true);
    expect(canCreateJob("protected")).toBe(false);
    expect(canCreateJob("unknown")).toBe(false);
  });

  it("formats available track metadata and omits absent values", () => {
    const track: Track = {
      id: "video-1",
      kind: "video",
      label: "1080p",
      language: "en",
      height: 1080,
      bandwidth: 2_500_000,
      codecs: "avc1.640028",
    };
    expect(formatTrackDetails(track)).toBe("en · 1080p · 2500 kbps · avc1.640028");
    expect(formatTrackDetails({ id: "audio-1", kind: "audio", label: "English" })).toBe("");
  });
});

