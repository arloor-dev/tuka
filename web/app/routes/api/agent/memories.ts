import type { LoaderFunctionArgs } from "react-router";

import {
  agentUnauthorizedResponse,
  fetchFromTuke,
  forwardTukeResponse,
  getAuthenticatedAgentUserId,
  tukeUnavailableResponse,
} from "~/lib/tuke-agent.server";

export async function loader({ request }: LoaderFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();

  const incoming = new URL(request.url).searchParams;
  const query = new URLSearchParams();
  for (const name of ["cursor", "limit"]) {
    const value = incoming.get(name);
    if (value !== null) query.set(name, value);
  }
  const suffix = query.toString() ? `?${query}` : "";

  try {
    const { response } = await fetchFromTuke(
      request,
      userId,
      `/api/chat/memories${suffix}`,
      { method: "GET" },
    );
    return forwardTukeResponse(response);
  } catch (error) {
    return tukeUnavailableResponse(error);
  }
}
