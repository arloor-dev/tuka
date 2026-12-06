import { useMemo, useState } from "react";
import type { LoaderFunctionArgs, MetaFunction } from "react-router";
import { Link, useLoaderData, useParams } from "react-router";
import { HomeIcon, SparklesIcon } from "@heroicons/react/24/outline";

import {
  EMPTY_SESSION_TITLE,
  EventMessage,
  ImageProxyContext,
  ImageViewer,
  buildToolExecutionIndex,
  extractSessionDetail,
  lastUserEventIndex,
  viewedImagesFromEvent,
} from "~/components/agent/agent-view";
import { SubagentDetailSidebar } from "~/components/agent/SubagentDetailSidebar";
import type { ToolExecution, ViewedImageSelection } from "~/components/agent/agent-view";
import { sharedImageProxyUrl } from "~/lib/agent-image-proxy";
import { fetchSharedSessionFromTuke } from "~/lib/tuke-agent.server";
import "./agent.css";

function sharedSessionTitle(data: ShareLoaderData | undefined): string {
  if (data?.status !== "ok") return "分享的会话";
  return extractSessionDetail(data.payload).session?.title?.trim() || EMPTY_SESSION_TITLE;
}

export const meta: MetaFunction = ({ data }) => {
  const shareData = data as ShareLoaderData | undefined;
  const title = sharedSessionTitle(shareData);
  const pageUrl = shareData?.pageUrl ?? "https://tuke.arloor.com/share";
  const imageUrl = new URL("/share-card-logo-v2.png", pageUrl).toString();
  return [
    { title },
    { property: "og:title", content: title },
    { property: "og:type", content: "website" },
    { property: "og:url", content: pageUrl },
    { property: "og:site_name", content: "Tuka Stock" },
    { name: "description", content: "查看分享的 AI 助手会话。" },
    { property: "og:description", content: "查看分享的 AI 助手会话。" },
    { property: "og:image", content: imageUrl },
    { property: "og:image:secure_url", content: imageUrl },
    { property: "og:image:type", content: "image/png" },
    { property: "og:image:width", content: "512" },
    { property: "og:image:height", content: "512" },
    { property: "og:image:alt", content: "Tuka Stock" },
    { name: "twitter:card", content: "summary" },
    { name: "twitter:image", content: imageUrl },
    { name: "robots", content: "noindex" },
  ];
};

const MAX_TOKEN_LENGTH = 64;
const PUBLIC_WEB_ORIGIN = "https://tuke.arloor.com";

type ShareLoaderData =
  | { status: "ok"; payload: unknown; pageUrl: string }
  | { status: "not_found"; pageUrl: string }
  | { status: "unavailable"; pageUrl: string };

// The landing page is public by design: anyone holding the link may read the
// conversation, so the loader never checks the login cookie.
export async function loader({ request, params }: LoaderFunctionArgs) {
  const token = params.token?.trim();
  const noStore = { "Cache-Control": "no-store" };
  const requestUrl = new URL(request.url);
  const pageUrl = new URL(`${requestUrl.pathname}${requestUrl.search}`, PUBLIC_WEB_ORIGIN);
  pageUrl.hash = "";
  const pageUrlString = pageUrl.toString();
  if (!token || token.length > MAX_TOKEN_LENGTH) {
    return Response.json(
      { status: "not_found", pageUrl: pageUrlString },
      { status: 404, headers: noStore },
    );
  }
  try {
    const { response } = await fetchSharedSessionFromTuke(request, token);
    if (response.status === 404) {
      return Response.json(
        { status: "not_found", pageUrl: pageUrlString },
        { status: 404, headers: noStore },
      );
    }
    if (!response.ok) {
      throw new Error(`tuke shared session responded ${response.status}`);
    }
    const payload: unknown = await response.json();
    return Response.json(
      { status: "ok", payload, pageUrl: pageUrlString },
      { headers: noStore },
    );
  } catch (error) {
    console.error("Failed to load shared session:", error);
    return Response.json(
      { status: "unavailable", pageUrl: pageUrlString },
      { status: 502, headers: noStore },
    );
  }
}

function BackHomeButton() {
  return (
    <Link to="/" className="share-home-button">
      <HomeIcon aria-hidden="true" />
      <span>回到首页</span>
    </Link>
  );
}

function ShareFallback({ message }: { message: string }) {
  return (
    <div className="share-page">
      <header className="share-header">
        <span className="share-title">
          <SparklesIcon aria-hidden="true" />
          <strong>分享的会话</strong>
        </span>
        <BackHomeButton />
      </header>
      <main className="share-fallback">
        <p>{message}</p>
      </main>
    </div>
  );
}

export default function SharePage() {
  const data = useLoaderData<typeof loader>() as unknown as ShareLoaderData;
  const token = useParams().token?.trim() ?? "";
  const imageProxyUrl = useMemo(() => sharedImageProxyUrl(token), [token]);
  const detail = useMemo(
    () => (data.status === "ok" ? extractSessionDetail(data.payload) : null),
    [data],
  );
  const events = detail?.events ?? [];
  const toolExecutions = useMemo(
    () => buildToolExecutionIndex(events),
    [events],
  );
  const lastUserIndex = lastUserEventIndex(events);
  const [viewedImages, setViewedImages] =
    useState<ViewedImageSelection | null>(null);
  const [selectedSubagent, setSelectedSubagent] =
    useState<ToolExecution | null>(null);
  const conversationImageGallery = useMemo(() => {
    const images: ViewedImageSelection["images"] = [];
    const offsets = new Map<string, number>();
    for (const event of events) {
      offsets.set(event.id, images.length);
      images.push(...viewedImagesFromEvent(event));
    }
    return { images, offsets };
  }, [events]);

  if (data.status === "not_found") {
    return <ShareFallback message="分享链接不存在或已失效。" />;
  }
  if (data.status === "unavailable") {
    return <ShareFallback message="分享内容暂时无法加载，请稍后重试。" />;
  }

  const title = detail?.session?.title?.trim() || EMPTY_SESSION_TITLE;

  return (
    <ImageProxyContext.Provider value={imageProxyUrl}>
      <div className="share-page">
        <header className="share-header">
          <span className="share-title">
            <SparklesIcon aria-hidden="true" />
            <strong>{title}</strong>
          </span>
          <BackHomeButton />
        </header>
        <main className="share-body agent-message-list" aria-label="分享的对话内容">
          <div className="agent-message-column">
            {events.length === 0 ? (
              <div className="share-fallback">
                <p>这个会话还没有内容。</p>
              </div>
            ) : (
              events.map((event, index) => (
                <EventMessage
                  key={event.id}
                  event={event}
                  eventIndex={index}
                  toolExecutions={toolExecutions}
                  isLastUser={index === lastUserIndex}
                  onOpenSubagent={(exec) => setSelectedSubagent(exec)}
                  onImageOpen={(images, initialIndex) => {
                    const offset = conversationImageGallery.offsets.get(event.id);
                    setViewedImages(
                      offset === undefined
                        ? { images, initialIndex }
                        : {
                            images: conversationImageGallery.images,
                            initialIndex: offset + initialIndex,
                          }
                    );
                  }}
                />
              ))
            )}
          </div>
        </main>
        {selectedSubagent && (
          <SubagentDetailSidebar
            execution={selectedSubagent}
            liveSteps={undefined}
            sessionRunning={false}
            onClose={() => setSelectedSubagent(null)}
            onOpenGallery={(images, initialIndex) =>
              setViewedImages({ images, initialIndex })
            }
          />
        )}
        {viewedImages && (
          <ImageViewer
            selection={viewedImages}
            onClose={() => setViewedImages(null)}
          />
        )}
      </div>
    </ImageProxyContext.Provider>
  );
}
