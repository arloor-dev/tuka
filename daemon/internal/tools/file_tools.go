package tools

import adktool "google.golang.org/adk/v2/tool"

// NewFileTools constructs the text-file toolset in a deterministic order.
// The optional Codex patch tool shares the other tools' file service.
func NewFileTools(cfg FileServiceConfig) ([]adktool.Tool, error) {
	service, err := NewFileService(cfg)
	if err != nil {
		return nil, err
	}
	constructors := []func(*FileService) (adktool.Tool, error){
		newReadTool,
		newWriteTool,
		newEditTool,
		newGrepTool,
		newGlobTool,
	}
	if cfg.EnableApplyPatch {
		constructors = append(constructors, newApplyPatchTool)
	}
	result := make([]adktool.Tool, 0, len(constructors))
	for _, constructor := range constructors {
		built, buildErr := constructor(service)
		if buildErr != nil {
			return nil, buildErr
		}
		result = append(result, built)
	}
	return result, nil
}
