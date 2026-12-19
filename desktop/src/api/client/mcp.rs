use super::*;

impl ApiClient {
    pub async fn mcp_request(
        &self,
        id: &str,
        revision: &str,
        action: &str,
        body: String,
        tools_id: &str,
        offset: usize,
    ) -> Result<(McpList, McpPage, usize)> {
        anyhow::ensure!(
            self.is_managed_local() && self.capabilities(false).await?.can("manageMcp"),
            "仅本机托管实例支持 MCP 管理，请检查守护进程版本"
        );
        let root = "/api/chat/mcp/servers";
        let path = format!("{root}/{id}");
        if !matches!(action, "list" | "tools") {
            let (method, url) = match action {
                "import" => (Method::POST, format!("{root}/import")),
                "edit" => (Method::PUT, path.clone()),
                "delete" => (Method::DELETE, path.clone()),
                "disabled-tools" => (Method::PUT, format!("{path}/disabled-tools")),
                "test" | "enable" | "disable" | "refresh" => {
                    (Method::POST, format!("{path}/{action}"))
                }
                _ => anyhow::bail!("无效 MCP 操作"),
            };
            let mut req = self
                .request(method, &url)
                .await?
                .timeout(std::time::Duration::from_secs(130));
            if !revision.is_empty() {
                req = req.header("If-Match", revision);
            }
            let response = req
                .header("Content-Type", "application/json")
                .body(body)
                .send()
                .await?;
            Self::check_json::<Value>(response, None).await?;
        }
        let list: McpList =
            Self::check_json(self.request(Method::GET, root).await?.send().await?, None).await?;
        let mut page = McpPage::default();
        let mut effective_offset = offset;
        if !tools_id.is_empty() && list.servers.iter().any(|s| s.id == tools_id) {
            let tools_path = format!("{root}/{tools_id}/tools");
            let url = format!("{tools_path}?offset={offset}");
            let first = Self::check_json::<McpPage>(
                self.request(Method::GET, &url).await?.send().await?,
                None,
            )
            .await;
            page = match first {
                Ok(p) => p,
                Err(_) if offset > 0 => {
                    effective_offset = 0;
                    let fallback_url = format!("{tools_path}?offset=0");
                    Self::check_json(
                        self.request(Method::GET, &fallback_url).await?.send().await?,
                        None,
                    )
                    .await?
                }
                Err(e) => return Err(e),
            };
        } else {
            effective_offset = 0;
        }
        Ok((list, page, effective_offset))
    }
}
