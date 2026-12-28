import { invoke } from "@tauri-apps/api/core";

export interface RssArticlePreview {
  title: string | null;
  description: string | null;
  siteName: string | null;
  via: string | null;
  image: string | null;
  authorImage: string | null;
  siteImage: string | null;
  publishedAt: string | null;
  authors: string[];
}

function previewCache<T>(limit: number) {
  type Entry = { promise: Promise<T | null>; expires: number; value?: T | null };
  const entries = new Map<string, Entry>();
  function load(key: string, request: () => Promise<T | null>) {
    const existing = entries.get(key);
    if (existing && existing.expires > Date.now()) return existing.promise;
    if (existing) entries.delete(key);
    if (entries.size >= limit) {
      const oldest = entries.keys().next();
      if (!oldest.done) entries.delete(oldest.value);
    }
    const entry: Entry = {
      promise: request().catch(() => null),
      expires: Date.now() + 10 * 60_000,
    };
    entries.set(key, entry);
    void entry.promise.then((result) => {
      entry.value = result;
      if (result === null) entry.expires = Date.now() + 60_000;
    });
    return entry.promise;
  }
  function peek(key: string) {
    const entry = entries.get(key);
    return entry && entry.expires > Date.now() ? entry.value : undefined;
  }
  return { load, peek };
}

const cacheArticle = previewCache<RssArticlePreview>(160);
export type YouTubeDetails = { title: string; channel: string };
const youtubeDetails = previewCache<YouTubeDetails>(128);

export function getYouTubeDetails(videoId: string) {
  return youtubeDetails.load(videoId, () => invoke<YouTubeDetails | null>("get_youtube_preview", { videoId }));
}

export function cachedRssArticlePreview(key: string): RssArticlePreview | null {
  return cacheArticle.peek(key) ?? null;
}

export function loadRssArticlePreview(
  key: string,
  feedUrl: string | null,
  articleUrl: string,
  onPreview: (preview: RssArticlePreview) => void,
): () => void {
  let disposed = false;

  void cacheArticle.load(key, () => invoke<RssArticlePreview | null>("get_rss_article_preview", {
    feedUrl,
    articleUrl,
  })).then((article) => {
    if (!disposed && article) onPreview(article);
  });

  return () => {
    disposed = true;
  };
}
