package openairesponses

import (
	"encoding/json"
	"strings"

	"github.com/openai/openai-go/v3/responses"

	tukamodel "github.com/arloor/tuka/daemon/internal/model"
)

// 按实际发送的工具声明识别豆包搜索，不按模型名猜测。方舟的不同模型可以共用这个搜索源。
func isDoubaoSearch(tool tukamodel.HostedToolDefinition) bool {
	var decl struct {
		Sources []string `json:"sources"`
	}
	return tool.Type == tukamodel.HostedToolWebSearch &&
		json.Unmarshal([]byte(tool.CatalogJSON()), &decl) == nil &&
		len(decl.Sources) == 1 && decl.Sources[0] == "doubao"
}

// 豆包可能把检索结果放在空 output_text 的 annotations 里，整次响应却仍是 completed。
// 搜索前的进度不是最终答案。只认明确的空终条，不能因搜索状态晚到、没有 phase 或
// 输出 token 很少就重发请求。缺少完整快照时保持原行为。
func doubaoContinuation(resp responses.Response, indexes map[string]int, messages map[int]*streamedMessage) json.RawMessage {
	if resp.ID == "" || resp.Status != responses.ResponseStatusCompleted || resp.JSON.Error.Valid() ||
		resp.JSON.IncompleteDetails.Valid() || len(resp.Output) < 2 {
		return nil
	}
	last := resp.Output[len(resp.Output)-1]
	if last.ID == "" || last.Type != "message" {
		return nil
	}
	search := -1
	for i, item := range resp.Output {
		switch item.Type {
		case "reasoning":
		case "message":
			if item.Status != "completed" || item.Role != "assistant" || len(item.Content) == 0 {
				return nil
			}
			for _, part := range item.Content {
				if part.Type != "output_text" || !part.JSON.Text.Valid() {
					return nil // 拒答等其他输出不能触发续跑。
				}
			}
		case "web_search_call":
			if item.Status != "completed" || item.ID == "" {
				return nil
			}
			search = i
		default:
			// 本地工具调用必须原样交给 ADK，不能借续跑重新执行。
			return nil
		}
	}
	if search < 0 {
		return nil
	}
	// 终态数组可能比流式 output_index 紧凑，按搜索项 ID 对齐后再检查增量。
	idx, ok := indexes[resp.Output[search].ID]
	if !ok || indexes[last.ID] <= idx {
		return nil
	}
	for i, msg := range messages {
		if i >= idx && (len(msg.done) > 0 || strings.TrimSpace(msg.text.String()) != "") {
			return nil
		}
	}
	for _, item := range resp.Output[search+1:] {
		for _, part := range item.Content {
			if item.Type == "message" && strings.TrimSpace(part.Text) != "" {
				return nil
			}
		}
	}

	type result struct {
		tukamodel.SearchSource
		Summary string `json:"summary,omitempty"`
	}
	var results []result
	for _, part := range last.Content {
		for _, a := range part.Annotations {
			if a.Type != "url_citation" {
				continue
			}
			// 逐条复用 URL 安全检查；临时结果不经过历史来源的条数/字节限制。
			// 相同网址也可能有不同摘要，按原顺序完整发送每条检索结果。
			var valid tukamodel.SearchSources
			valid.Add(a.URL, "")
			if len(valid) == 0 {
				continue
			}
			var extra struct {
				Summary string `json:"summary"`
			}
			// summary 是方舟扩展字段，SDK 的标准 URLCitation 类型不包含它。
			_ = json.Unmarshal([]byte(a.RawJSON()), &extra)
			valid[0].Title = a.Title // 持久化标题的长度上限也不套用到本次请求。
			results = append(results, result{valid[0], extra.Summary})
		}
	}
	if len(results) == 0 {
		return nil
	}
	data, _ := json.Marshal(results)
	return data
}
