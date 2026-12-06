import type { LoaderFunctionArgs } from "react-router";
import { getSession } from "~/lib/sessions.server";
import { searchStockCodes } from "~/lib/stock-search.server";

export async function loader({ request }: LoaderFunctionArgs) {
    const session = await getSession(request.headers.get("Cookie"));
    if (!session.has("userId")) {
        return Response.json({ ok: false, message: "Unauthorized" }, { status: 401 });
    }

    const url = new URL(request.url);
    const query = url.searchParams.get("q") ?? "";

    try {
        const results = await searchStockCodes(query);
        return Response.json(
            {
                ok: true,
                data: results,
            },
            {
                headers: {
                    "Cache-Control": "no-store",
                },
            },
        );
    } catch (error) {
        return Response.json(
            {
                ok: false,
                message: error instanceof Error ? error.message : "搜索股票失败",
            },
            { status: 500 },
        );
    }
}