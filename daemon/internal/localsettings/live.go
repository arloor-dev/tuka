package localsettings

import (
	"context"
	"encoding/json"
	"errors"
	"time"
)

// Keep SQLite choices separate: they take precedence over the env/file model,
// but must never get copied into config.json when editing unrelated fields.
type Candidate struct {
	File           FileConfig
	Choices        map[string]ModelChoice
	Default        string
	SubagentModels *SubagentModelsConfig
	RequireDefault bool
	PreferenceOnly bool // Never apply unrelated disk edits from a non-management request.
}

// Prepare is called with the store locked. Neither it nor its non-failing
// publication step may call back into Store. No remote I/O during preparation.
type Prepare func(context.Context, Candidate) (publish func(), err error)

var ErrRuntimeConfig = errors.New("无法应用设置，请检查工作目录、模型连接地址及上下文参数")

func (s *Store) Candidate(ctx context.Context) (Candidate, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.candidateLocked(ctx)
}

func (s *Store) candidateLocked(ctx context.Context) (Candidate, error) {
	cfg, err := LoadFile(s.configPath)
	if err != nil {
		return Candidate{}, err
	}
	dm, err := s.getKV(ctx, KeyDefaultModel)
	if err != nil && !errors.Is(err, ErrNotFound) {
		return Candidate{}, err
	}
	choices, err := s.readModelChoicesLocked(ctx)
	if err != nil {
		return Candidate{}, err
	}
	subagents, err := s.readSubagentModelsLocked(ctx)
	return Candidate{File: cfg, Default: dm, Choices: choices, SubagentModels: subagents}, err
}

// Select updates only the narrow preference API's fields. A headless config
// file may be read-only; the preferences are still durable in SQLite.
func (s *Store) Select(ctx context.Context, source string, choice ModelChoice, provider string, headless bool, prepare Prepare) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, err := s.candidateLocked(ctx)
	if err != nil {
		return err
	}
	next.PreferenceOnly = true
	if source != "" {
		next.Choices[source] = choice
	}
	if provider != "" {
		next.Default = provider
		next.RequireDefault = true
		if !headless {
			next.File.DefaultModel = provider
		}
	}
	publish, err := prepare(ctx, next)
	if err != nil {
		return err
	}
	if err = s.commitLocked(ctx, next, writes{file: provider != "" && !headless, defaultModel: provider != "", choices: source != ""}); err != nil {
		return err
	}
	publish()
	return nil
}

// OAuth account changes live in a separate credential store. Even logout
// without a config.json change must re-resolve the available providers.
func (s *Store) RefreshOAuth(ctx context.Context, activate bool, prepare Prepare) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, err := s.candidateLocked(ctx)
	if err != nil {
		return err
	}
	write := activate && next.File.OpenAI.AuthMode != OpenAIAuthModeChatGPTOAuth
	if write {
		next.File.OpenAI.AuthMode = OpenAIAuthModeChatGPTOAuth
	}
	publish, err := prepare(ctx, next)
	if err != nil {
		return err
	}
	if write {
		if err = SaveFile(s.configPath, next.File); err != nil {
			return err
		}
	}
	publish()
	return nil
}

type writes struct{ file, defaultModel, choices, subagentModels bool }

// Stage both SQLite preferences in a single transaction before the atomic
// file replace. A failed file write rolls back both preferences.
func (s *Store) commitLocked(ctx context.Context, next Candidate, save writes) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	if s.db == nil || (!save.defaultModel && !save.choices && !save.subagentModels) {
		if save.file {
			if err := SaveFile(s.configPath, next.File); err != nil {
				return err
			}
		}
		if save.choices {
			s.modelChoiceMemory = next.Choices
		}
		if save.subagentModels && next.SubagentModels != nil {
			copyVal := *next.SubagentModels
			s.subagentModelsMemory = &copyVal
		}
		return nil
	}
	tx, err := s.db.BeginTx(context.WithoutCancel(ctx), nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	now := time.Now().UTC().Format(time.RFC3339Nano)
	if save.defaultModel {
		if _, err = tx.ExecContext(ctx, upsertSetting, KeyDefaultModel, next.Default, now); err != nil {
			return err
		}
	}
	if save.choices {
		raw, err := json.Marshal(next.Choices)
		if err != nil {
			return err
		}
		if _, err = tx.ExecContext(ctx, upsertSetting, KeyModelChoices, string(raw), now); err != nil {
			return err
		}
	}
	if save.subagentModels && next.SubagentModels != nil {
		raw, err := json.Marshal(*next.SubagentModels)
		if err != nil {
			return err
		}
		if _, err = tx.ExecContext(ctx, upsertSetting, KeySubagentModels, string(raw), now); err != nil {
			return err
		}
	}
	if save.file {
		if err = SaveFile(s.configPath, next.File); err != nil {
			return err
		}
	}
	return tx.Commit()
}
