import type { ProtectionStatus, Track } from "./types";

export function formatTrackDetails(track: Track): string {
  return [
    track.language,
    track.height ? `${track.height}p` : undefined,
    track.bandwidth ? `${Math.round(track.bandwidth / 1000)} kbps` : undefined,
    track.codecs,
  ]
    .filter(Boolean)
    .join(" · ");
}

export function canCreateJob(protection: ProtectionStatus): boolean {
  return protection === "clear";
}

