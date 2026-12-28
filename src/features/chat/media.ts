import { AttachmentLease } from "../../data/AttachmentLease";
import { getMatrixImagePath, releaseMatrixMedia } from "./api";

export function acquireMatrixMedia(request: unknown, previewEdge?: number): AttachmentLease {
  return new AttachmentLease(crypto.randomUUID(), request, {
    acquire: (params, id) => getMatrixImagePath(params, id, previewEdge),
    release: releaseMatrixMedia,
    cancelPending: true,
  });
}
