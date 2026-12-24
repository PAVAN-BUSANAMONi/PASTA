# Clear HLS test fixture

These playlists and transport-stream segments are synthetic local test media generated with FFmpeg's `testsrc` and `sine` sources. They contain no service media or user data. The master playlist describes two video variants and one English audio rendition; each rendition is about six seconds long.

Serve them with `pnpm demo:serve`. The fixture is intended for local inspection and later download/resume integration tests.

