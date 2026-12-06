import { executeQuerySingle, pool } from "~/lib/db.server";
import { fetchTukeModelCatalog } from "~/lib/tuke-agent.server";

// The model list is owned by tuke: it reports which providers its process
// actually assembled. This module only layers the per-user default on top.
export interface AgentModelNames {
  defaultModel: string;
  models: string[];
}

export async function getAgentModelNames(): Promise<AgentModelNames> {
  const catalog = await fetchTukeModelCatalog();
  return {
    defaultModel: catalog.defaultModel,
    models: catalog.models.map((model) => model.name),
  };
}

function normalizeStoredModel(
  value: unknown,
  catalog: AgentModelNames,
): string {
  const model =
    typeof value === "string" ? value.trim().toLowerCase() : "";
  return catalog.models.includes(model) ? model : catalog.defaultModel;
}

export async function getUserDefaultAgentModel(
  userId: string,
): Promise<string> {
  const [catalog, row] = await Promise.all([
    getAgentModelNames(),
    executeQuerySingle<{ default_model: string | null }>(
      "SELECT default_model FROM users WHERE email = ? AND deleted = 0",
      [userId],
    ),
  ]);
  return normalizeStoredModel(row?.default_model, catalog);
}

export async function setUserDefaultAgentModel(
  userId: string,
  model: string,
): Promise<string | null> {
  const [result] = await pool.execute(
    "UPDATE users SET default_model = ? WHERE email = ? AND deleted = 0",
    [model, userId],
  );
  const affectedRows =
    result && typeof result === "object" && "affectedRows" in result
      ? Number((result as { affectedRows?: unknown }).affectedRows)
      : 0;
  if (affectedRows > 0) return model;

  const row = await executeQuerySingle<{ default_model: string | null }>(
    "SELECT default_model FROM users WHERE email = ? AND deleted = 0",
    [userId],
  );
  return row
    ? normalizeStoredModel(row.default_model, await getAgentModelNames())
    : null;
}

export async function agentModelSettingsResponse(defaultModel: string) {
  const catalog = await getAgentModelNames();
  return {
    defaultModel,
    models: catalog.models,
  };
}
