import type { LoaderFunctionArgs } from "react-router";

import {
  agentUnauthorizedResponse,
  fetchFromTuka,
  forwardTukaResponse,
  getAuthenticatedAgentUserId,
  tukaUnavailableResponse,
} from "~/lib/tuka-agent.server";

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
    const { response } = await fetchFromTuka(
      request,
      userId,
      `/api/chat/memories${suffix}`,
      { method: "GET" },
    );
    return forwardTukaResponse(response);
  } catch (error) {
    return tukaUnavailableResponse(error);
  }
}
