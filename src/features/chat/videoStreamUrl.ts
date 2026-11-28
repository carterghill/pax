import { isMatrixMediaUri } from "../../utils/matrixMessageHtml.ts";

/** Only a plain Matrix content URI may appear in a player URL. Webviews can log
 * failed resource URLs independently of the application's own diagnostics. */
export function plainVideoStreamUrl(request: unknown, baseUrl: string, mimeType?: string | null): string | null {
  if (!request || typeof request !== "object" || !("source" in request)) return null;
  const source = request.source;
  if (!source || typeof source !== "object" || "file" in source || !("url" in source)) return null;
  if (typeof source.url !== "string" || !isMatrixMediaUri(source.url)) return null;
  const ext = mimeType === "video/webm" ? "webm" : mimeType === "video/quicktime" ? "mov" : "mp4";
  return `${baseUrl}/download.${ext}?mxc=${encodeURIComponent(source.url)}`;
}
