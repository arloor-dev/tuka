package tools

import adktool "google.golang.org/adk/v2/tool"

// NewFileTools constructs the complete Kimi-compatible text-file toolset in a
// deterministic order. Images and videos are rejected rather than decoded as text.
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
