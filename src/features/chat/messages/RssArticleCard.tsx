import { memo, useEffect, useMemo, useRef, useState, type SyntheticEvent } from "react";
import { ExternalLink, Eye, EyeOff, Play, Rss } from "lucide-react";
import { IframePlayer } from "../../../components/LinkEmbed";
import { resolveEmbed, type IframeEmbed } from "../../../utils/urlEmbed";
import { useTheme } from "../../../theme/ThemeContext";
import { useMediaPreviewConfig, useRoomMediaScope } from "../../../context/MediaPreviewContext";
import { formatRssPublication, type RssArticleCandidate } from "./rssArticle";
import { cachedRssArticlePreview, getRssPreviewImage, loadRssArticlePreview, type RssArticlePreview } from "./rssPreview";

export function useRssArticlePreview(candidate: RssArticleCandidate | null, eventId: string) {
  const rowRef = useRef<HTMLDivElement>(null);
  const { roomId, joinRule } = useRoomMediaScope();
  const { isMediaVisible, setOverride } = useMediaPreviewConfig();
  // The subscription lookup can refine the feed URL without changing the article.
  const itemKey = candidate && roomId
    ? JSON.stringify(["rss", eventId, candidate.url])
    : null;
  // Configured RSS bot announcements follow media preferences even in encrypted rooms.
  const allowed = !!itemKey && isMediaVisible(roomId, joinRule, itemKey);
  const feedUrl = allowed ? candidate?.previewFeedUrl ?? null : null;
  const articleUrl = allowed ? candidate?.url : undefined;
  const key = articleUrl ? JSON.stringify([feedUrl, articleUrl]) : null;
  const cached = useMemo(() => key ? cachedRssArticlePreview(key) : null, [key]);
  const [result, setResult] = useState<{ articleUrl: string; preview: RssArticlePreview } | null>(null);

  useEffect(() => {
    if (!key || !articleUrl || !rowRef.current) return;

    const load = () =>
      loadRssArticlePreview(key, feedUrl, articleUrl, (preview) => {
        setResult((previous) => {
          if (previous?.articleUrl !== articleUrl) return { articleUrl, preview };
          const images = { ...preview.images };
          for (const field of ["authorImage", "siteImage", "image"] as const) {
            if (preview.article[field] === previous.preview.article[field]) {
              images[field] ??= previous.preview.images[field];
            }
          }
          return { articleUrl, preview: { ...preview, images } };
        });
      });

    if (typeof IntersectionObserver === "undefined") return load();

    let disposed = false;
    let cancelLoad: (() => void) | undefined;
    const observer = new IntersectionObserver((entries) => {
      if (disposed || cancelLoad || !entries.some((entry) => entry.isIntersecting)) return;
      observer.disconnect();
      cancelLoad = load();
    }, { rootMargin: "200px" });
    observer.observe(rowRef.current);
    return () => {
      disposed = true;
      observer.disconnect();
      cancelLoad?.();
    };
  }, [articleUrl, feedUrl, key]);

  // A subscription lookup may refine the feed URL for the same article.
  // Keep the displayed article while that lookup's preview is loading.
  return {
    rowRef,
    preview: result && result.articleUrl === articleUrl ? result.preview : cached,
    reveal: itemKey && !allowed ? () => setOverride(roomId, itemKey, true) : undefined,
    hide: itemKey && allowed ? () => setOverride(roomId, itemKey, false) : undefined,
  };
}

function YouTubePreview({ embed, href, title, poster, description }: {
  embed: IframeEmbed;
  href: string;
  title: string;
  poster?: string;
  description?: string | null;
}) {
  const { palette, spacing, typography } = useTheme();
  const [playing, setPlaying] = useState(false);
  const [fallback, setFallback] = useState<string>();
  useEffect(() => {
    if (playing || poster || !embed.thumbnail) return;
    let active = true;
    void getRssPreviewImage(embed.thumbnail).then((image) => {
      if (active && image) setFallback(image);
    });
    return () => { active = false; };
  }, [embed.thumbnail, playing, poster]);

  const playerUrl = new URL(embed.src);
  playerUrl.searchParams.set("autoplay", "1");
  const image = poster ?? fallback;
  return (
    <>
      <div style={{ aspectRatio: "16 / 9", borderRadius: spacing.unit * 1.5, overflow: "hidden", background: "#111" }}>
        {playing ? (
          <IframePlayer embed={{ ...embed, title, src: playerUrl.href }} href={href} />
        ) : (
          <button
            type="button"
            aria-label={`Play ${title}`}
            onClick={() => setPlaying(true)}
            style={{
              display: "grid", placeItems: "center", position: "relative", width: "100%", height: "100%",
              cursor: "pointer", background: "transparent", border: 0, padding: 0, outlineOffset: -3,
            }}
          >
            {image && <img src={image} alt="" style={{ position: "absolute", inset: 0, width: "100%", height: "100%", objectFit: "cover" }} />}
            <span style={{
              position: "relative", display: "grid", placeItems: "center", width: 64, height: 44,
              borderRadius: 12, background: embed.color, boxShadow: "0 2px 12px #0005",
            }}>
              <Play size={24} fill="white" color="white" aria-hidden />
            </span>
          </button>
        )}
      </div>
      <a
        href={href} target="_blank" rel="noopener noreferrer"
        style={{
          display: "block", marginTop: spacing.unit * 2, color: palette.textHeading,
          fontSize: typography.fontSizeBase + 2, fontWeight: typography.fontWeightBold,
          lineHeight: 1.35, overflowWrap: "anywhere", textDecoration: "none",
        }}
      >
        {title} <ExternalLink size={13} aria-hidden color={palette.textSecondary} />
      </a>
      {description && description !== title && (
        <p style={{
          margin: `${spacing.unit}px 0 0`, fontSize: typography.fontSizeSmall, lineHeight: 1.5,
          color: palette.textSecondary, overflowWrap: "anywhere", display: "-webkit-box",
          WebkitLineClamp: 3, WebkitBoxOrient: "vertical", overflow: "hidden",
        }}>{description}</p>
      )}
    </>
  );
}

const headlineLines = 2;
const summaryLines = 3;
const thumbnailWidth = 128;
const thumbnailHeight = 80;

export const RssArticleCard = memo(function RssArticleCard({
  candidate,
  preview,
  onReveal,
  onHide,
  sender,
  postedAt,
}: {
  candidate: RssArticleCandidate;
  preview: RssArticlePreview | null;
  onReveal?: () => void;
  onHide?: () => void;
  sender: string;
  postedAt: string;
}) {
  const { palette, spacing, typography } = useTheme();
  const [brokenImages, setBrokenImages] = useState(() => new Set<string>());
  const previewLabel = onReveal ? "Load external preview" : "Hide preview";
  const PreviewIcon = onReveal ? Eye : EyeOff;
  const embed = useMemo(() => resolveEmbed(candidate.url), [candidate.url]);
  const youtube = embed?.kind === "iframe" && embed.provider === "YouTube" ? embed : null;
  const article = preview?.article;
  const via = article?.via || candidate.via;
  const preferAnnouncement = candidate.via && !article?.via;
  const site = youtube ? "YouTube" : (!preferAnnouncement && article?.siteName) || candidate.siteName || candidate.hostname;
  const usableImage = (src?: string) => src && !brokenImages.has(src) ? src : undefined;
  const authorImage = usableImage(preview?.images.authorImage);
  const siteImage = !via || article?.siteName === site ? usableImage(preview?.images.siteImage) : undefined;
  const badgeImage = authorImage ?? siteImage;
  const articleImage = usableImage(preview?.images.image);
  const hideBrokenImage = (event: SyntheticEvent<HTMLImageElement>) => {
    const src = event.currentTarget.getAttribute("src");
    if (!src) return;
    setBrokenImages((previous) => previous.has(src) ? previous : new Set(previous).add(src));
  };
  const authors = article?.authors.join(", ") || (youtube && candidate.siteName !== site ? candidate.siteName : undefined);
  const metadataTitle = youtube ? article?.title?.replace(/ - YouTube$/i, "").trim() : article?.title;
  const useHeadline = preferAnnouncement || (youtube && metadataTitle === "YouTube");
  const title = (!useHeadline && metadataTitle) || candidate.headline || candidate.hostname;
  const description = article?.description;
  const published = formatRssPublication(article?.publishedAt);
  const byline = [authors, site, published?.label, via && `via ${via}`].filter(Boolean).join(" · ");
  const headlineLineHeight = typography.fontSizeBase * 1.35;
  const summaryLineHeight = typography.fontSizeSmall * 1.4;
  const bylineLineHeight = typography.fontSizeSmall * 1.35;
  const bodyHeight = Math.max(
    thumbnailHeight,
    headlineLines * headlineLineHeight + spacing.unit + summaryLines * summaryLineHeight,
  );

  return (
    <article
      style={{
        boxSizing: "border-box",
        maxWidth: 640,
        padding: spacing.unit * 3,
        border: `1px solid ${palette.border}`,
        borderRadius: spacing.unit * 2,
        backgroundColor: palette.bgTertiary,
      }}
    >
      <header
        style={{
          display: "flex",
          alignItems: "center",
          gap: spacing.unit * 2,
          height: Math.max(28, bylineLineHeight * 2),
          marginBottom: spacing.unit * 2,
          color: palette.textSecondary,
          fontSize: typography.fontSizeSmall,
          lineHeight: `${bylineLineHeight}px`,
        }}
      >
        <span
          aria-hidden
          style={{
            display: "grid",
            placeItems: "center",
            width: 28,
            height: 28,
            flexShrink: 0,
            overflow: "hidden",
            borderRadius: "50%",
            backgroundColor: palette.bgHover,
          }}
        >
          {badgeImage ? (
            <img
              src={badgeImage}
              onError={hideBrokenImage}
              alt=""
              width={28}
              height={28}
              style={{ objectFit: authorImage ? "cover" : "contain" }}
            />
          ) : <Rss size={15} />}
        </span>
        <span
          style={{
            minWidth: 0,
            overflow: "hidden",
            overflowWrap: "anywhere",
            display: "-webkit-box",
            WebkitLineClamp: 2,
            WebkitBoxOrient: "vertical",
          }}
          title={`${byline}\nPosted by ${sender} · ${postedAt}`}
        >
          {authors && (
            <>
              <strong style={{ color: palette.textHeading }}>{authors}</strong>
              <span aria-hidden> · </span>
            </>
          )}
          {via ? (
            <span style={{ color: palette.textHeading, fontWeight: typography.fontWeightMedium }}>{site}</span>
          ) : site}
          {published && (
            <>
              <span aria-hidden> · </span>
              <time dateTime={published.dateTime}>{published.label}</time>
            </>
          )}
          {via && <span style={{ fontSize: "0.85em", whiteSpace: "nowrap" }}> · via {via}</span>}
        </span>
        {(onReveal || onHide) && (
          <button
            type="button"
            title={previewLabel}
            aria-label={previewLabel}
            onClick={onReveal ?? onHide}
            style={{ marginLeft: "auto", padding: 4, color: "inherit", background: "transparent", border: 0, cursor: "pointer" }}
          >
            <PreviewIcon size={15} aria-hidden />
          </button>
        )}
      </header>
      {youtube ? (
        onReveal ? (
          <a href={candidate.url} target="_blank" rel="noopener noreferrer" style={{ color: palette.textHeading, overflowWrap: "anywhere" }}>
            {title} <ExternalLink size={12} aria-hidden />
          </a>
        ) : (
          <YouTubePreview key={candidate.url} embed={youtube} href={candidate.url} title={title} poster={articleImage} description={description} />
        )
      ) : (
        /* Keep article height independent of when metadata and images arrive. */
        <div style={{ display: "flex", alignItems: "flex-start", gap: spacing.unit * 3, height: bodyHeight }}>
          <div style={{ flex: 1, minWidth: 0 }}>
            <a
              href={candidate.url}
              target="_blank"
              rel="noopener noreferrer"
              title={title}
              style={{
                display: "-webkit-box",
                WebkitLineClamp: headlineLines,
                WebkitBoxOrient: "vertical",
                height: headlineLineHeight * headlineLines,
                overflow: "hidden",
                color: palette.textHeading,
                fontSize: typography.fontSizeBase,
                fontWeight: typography.fontWeightBold,
                lineHeight: `${headlineLineHeight}px`,
                textUnderlineOffset: "0.18em",
                overflowWrap: "anywhere",
              }}
            >
              {title} <ExternalLink size={12} aria-hidden style={{ verticalAlign: "baseline", color: palette.textSecondary }} />
            </a>
            {description && (
              <p style={{
                margin: `${spacing.unit}px 0 0`,
                display: "-webkit-box",
                WebkitLineClamp: summaryLines,
                WebkitBoxOrient: "vertical",
                overflow: "hidden",
                overflowWrap: "anywhere",
                fontSize: typography.fontSizeSmall,
                color: palette.textSecondary,
                lineHeight: `${summaryLineHeight}px`,
              }}>
                {description}
              </p>
            )}
          </div>
          {!onReveal && <div
            aria-hidden
            style={{
              position: "relative",
              width: `min(30%, ${thumbnailWidth}px)`,
              aspectRatio: `${thumbnailWidth} / ${thumbnailHeight}`,
              flexShrink: 0,
              overflow: "hidden",
              borderRadius: spacing.unit,
            }}
          >
            {articleImage && (
              <img
                src={articleImage}
                onError={hideBrokenImage}
                alt=""
                style={{ position: "absolute", inset: 0, width: "100%", height: "100%", objectFit: "cover" }}
              />
            )}
          </div>}
        </div>
      )}
    </article>
  );
});
