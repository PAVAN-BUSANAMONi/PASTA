import { createReadStream, existsSync } from "node:fs";
import { createServer } from "node:http";
import { dirname, extname, join, normalize } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..", "fixtures", "clear-hls");
const mimeTypes = {
  ".m3u8": "application/vnd.apple.mpegurl; charset=utf-8",
  ".mpd": "application/dash+xml; charset=utf-8",
  ".ts": "video/mp2t",
  ".vtt": "text/vtt; charset=utf-8",
};

createServer((request, response) => {
  const requestedPath = request.url === "/" ? "/master.m3u8" : request.url ?? "/master.m3u8";
  const filePath = normalize(join(root, requestedPath));
  if (!filePath.startsWith(root) || !existsSync(filePath)) {
    response.writeHead(404, { "Content-Type": "text/plain" });
    response.end("Fixture not found");
    return;
  }
  response.writeHead(200, { "Content-Type": mimeTypes[extname(filePath)] ?? "text/plain; charset=utf-8" });
  createReadStream(filePath).pipe(response);
}).listen(4174, "127.0.0.1", () => {
  console.log("PASTA clear-HLS fixture: http://127.0.0.1:4174/master.m3u8");
});

