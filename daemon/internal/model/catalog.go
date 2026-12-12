package model

import (
	"errors"
	"fmt"

	"github.com/arloor/tuka/daemon/internal/contracts"
)

var ErrNoCatalogModels = errors.New("model catalog has no usable models")

// MapThinking maps canonical effort levels to a provider's supported wire
// effort without leaking provider protocol into the bridge.
func MapThinking(provider string, requested ThinkingLevel, allowDowngrade bool) (string, error) {
	switch provider {
	case "deepseek":
		switch requested {
		case "", ThinkingOff:
			return "disabled", nil
		case ThinkingLow:
			return "low", nil
		case ThinkingMedium, ThinkingHigh:
			return "high", nil
		case ThinkingXHigh, ThinkingMax:
			return "max", nil
		}
	case "deepseek_responses":
		switch requested {
		case "", ThinkingOff:
			return "none", nil
		case ThinkingLow:
			return "low", nil
		case ThinkingMedium, ThinkingHigh:
			return "high", nil
		case ThinkingXHigh, ThinkingMax:
			return "max", nil
		}
	case "openai":
		switch requested {
		case "", ThinkingOff:
			return "none", nil
		case ThinkingMinimal, ThinkingLow, ThinkingMedium, ThinkingHigh, ThinkingXHigh, ThinkingMax:
			return string(requested), nil
		}
	case "grok_responses":
		switch requested {
		case "", ThinkingOff:
			return "none", nil
		case ThinkingLow, ThinkingMedium, ThinkingHigh, ThinkingXHigh:
			return string(requested), nil
		case ThinkingMax:
			if allowDowngrade {
				return "xhigh", nil
			}
		}
	case "gemini":
		switch requested {
		case "", ThinkingOff:
			return "none", nil
		case ThinkingMinimal:
			return "MINIMAL", nil
		case ThinkingLow:
			return "LOW", nil
		case ThinkingMedium:
			return "MEDIUM", nil
		case ThinkingHigh:
			return "HIGH", nil
		case ThinkingXHigh:
			return "XHIGH", nil
		case ThinkingMax:
			if allowDowngrade {
				return "XHIGH", nil
			}
		}
	}
	if allowDowngrade {
		return "high", nil
	}
	return "", contracts.E(
		contracts.ErrUnsupportedCapability,
		fmt.Sprintf("%s does not support thinking level %q", provider, requested),
		nil,
	)
}
