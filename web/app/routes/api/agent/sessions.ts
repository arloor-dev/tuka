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
  const query = new URL(request.url).search;

  try {
    const { response } = await fetchFromTuke(
      request,
      userId,
      `/api/chat/sessions${query}`,
      { method: "GET" },
    );
    return forwardTukeResponse(response);
  } catch (error) {
    return tukeUnavailableResponse(error);
  }
}
