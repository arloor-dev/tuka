package api

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/scheduletask"
)

type fakeScheduleAPI struct {
	tasks   map[int64]scheduletask.Task
	nextID  int64
	createE error
	runNowE error
}

func (f *fakeScheduleAPI) List(_ context.Context, userID string) ([]scheduletask.Task, error) {
	var out []scheduletask.Task
	for _, task := range f.tasks {
		if task.UserID == userID {
			out = append(out, task)
		}
	}
	return out, nil
}

func (f *fakeScheduleAPI) Get(_ context.Context, userID string, id int64) (scheduletask.Task, error) {
	task, ok := f.tasks[id]
	if !ok || task.UserID != userID {
		return scheduletask.Task{}, scheduletask.ErrNotFound
	}
	return task, nil
}

func (f *fakeScheduleAPI) Create(_ context.Context, userID string, draft scheduletask.Draft) (scheduletask.Task, error) {
	if f.createE != nil {
		return scheduletask.Task{}, f.createE
	}
	if f.tasks == nil {
		f.tasks = map[int64]scheduletask.Task{}
	}
	f.nextID++
	now := time.Date(2026, 8, 27, 1, 0, 0, 0, time.UTC)
	next := now.Add(time.Hour)
	task := scheduletask.Task{
		ID: f.nextID, UserID: userID, Name: draft.Name, Prompt: draft.Prompt,
		Kind: draft.Kind, TimeOfDay: draft.TimeOfDay, Weekday: draft.Weekday,
		Timezone: draft.Timezone, Enabled: draft.Enabled, NextRunAt: &next,
		CreatedAt: now, UpdatedAt: now,
	}
	f.tasks[task.ID] = task
	return task, nil
}

func (f *fakeScheduleAPI) Update(_ context.Context, userID string, id int64, draft scheduletask.Draft) (scheduletask.Task, error) {
	task, err := f.Get(context.Background(), userID, id)
	if err != nil {
		return scheduletask.Task{}, err
	}
	task.Name = draft.Name
	task.Prompt = draft.Prompt
	task.Kind = draft.Kind
	task.TimeOfDay = draft.TimeOfDay
	task.Weekday = draft.Weekday
	task.Enabled = draft.Enabled
	f.tasks[id] = task
	return task, nil
}

func (f *fakeScheduleAPI) Delete(_ context.Context, userID string, id int64) error {
	task, ok := f.tasks[id]
	if !ok || task.UserID != userID {
		return scheduletask.ErrNotFound
	}
	delete(f.tasks, id)
	return nil
}

func (f *fakeScheduleAPI) RunNow(_ context.Context, userID string, id int64) (scheduletask.Task, error) {
	if f.runNowE != nil {
		return scheduletask.Task{}, f.runNowE
	}
	task, err := f.Get(context.Background(), userID, id)
	if err != nil {
		return scheduletask.Task{}, err
	}
	now := time.Date(2026, 8, 27, 2, 0, 0, 0, time.UTC)
	task.LastStatus = scheduletask.StatusRunning
	task.LastRunAt = &now
	f.tasks[id] = task
	return task, nil
}

func TestScheduleCRUD(t *testing.T) {
	fake := &fakeScheduleAPI{}
	server, _ := testServer(t, func(cfg *Config) { cfg.Schedules = fake })

	create := httptest.NewRequest(http.MethodPost, "/api/chat/schedules", strings.NewReader(
		`{"name":"早报","prompt":"总结行情","scheduleKind":"weekdays","timeOfDay":"08:30","enabled":true}`))
	setTestIdentity(create, "demo@arloor.com")
	recorder := httptest.NewRecorder()
	server.ServeHTTP(recorder, create)
	if recorder.Code != http.StatusCreated {
		t.Fatalf("create status = %d body=%s", recorder.Code, recorder.Body.String())
	}
	var created struct {
		Schedule ScheduleView `json:"schedule"`
	}
	if err := json.Unmarshal(recorder.Body.Bytes(), &created); err != nil {
		t.Fatal(err)
	}
	if created.Schedule.ID == 0 || created.Schedule.ScheduleLabel != "每个工作日 08:30" {
		t.Fatalf("created = %#v", created.Schedule)
	}

	list := httptest.NewRequest(http.MethodGet, "/api/chat/schedules", nil)
	setTestIdentity(list, "demo@arloor.com")
	listRec := httptest.NewRecorder()
	server.ServeHTTP(listRec, list)
	if listRec.Code != http.StatusOK || !strings.Contains(listRec.Body.String(), `"早报"`) {
		t.Fatalf("list = %d %s", listRec.Code, listRec.Body.String())
	}

	update := httptest.NewRequest(http.MethodPut, "/api/chat/schedules/1", strings.NewReader(
		`{"name":"晚报","prompt":"复盘","scheduleKind":"daily","timeOfDay":"15:10","enabled":true}`))
	setTestIdentity(update, "demo@arloor.com")
	updateRec := httptest.NewRecorder()
	server.ServeHTTP(updateRec, update)
	if updateRec.Code != http.StatusOK || !strings.Contains(updateRec.Body.String(), `"晚报"`) {
		t.Fatalf("update = %d %s", updateRec.Code, updateRec.Body.String())
	}

	del := httptest.NewRequest(http.MethodDelete, "/api/chat/schedules/1", nil)
	setTestIdentity(del, "demo@arloor.com")
	delRec := httptest.NewRecorder()
	server.ServeHTTP(delRec, del)
	if delRec.Code != http.StatusNoContent {
		t.Fatalf("delete = %d %s", delRec.Code, delRec.Body.String())
	}
}

func TestCreateScheduleRequiresFeishuBind(t *testing.T) {
	fake := &fakeScheduleAPI{createE: scheduletask.ErrNotBound}
	server, _ := testServer(t, func(cfg *Config) { cfg.Schedules = fake })
	request := httptest.NewRequest(http.MethodPost, "/api/chat/schedules", strings.NewReader(
		`{"name":"早报","prompt":"总结","scheduleKind":"daily","timeOfDay":"08:30","enabled":true}`))
	setTestIdentity(request, "demo@arloor.com")
	recorder := httptest.NewRecorder()
	server.ServeHTTP(recorder, request)
	if recorder.Code != http.StatusConflict {
		t.Fatalf("status = %d body=%s", recorder.Code, recorder.Body.String())
	}
}

func TestSchedulesUnavailableWithoutService(t *testing.T) {
	server, _ := testServer(t)
	request := httptest.NewRequest(http.MethodGet, "/api/chat/schedules", nil)
	setTestIdentity(request, "demo@arloor.com")
	recorder := httptest.NewRecorder()
	server.ServeHTTP(recorder, request)
	if recorder.Code != http.StatusServiceUnavailable {
		t.Fatalf("status = %d", recorder.Code)
	}
}

func TestRunSchedule(t *testing.T) {
	fake := &fakeScheduleAPI{}
	server, _ := testServer(t, func(cfg *Config) { cfg.Schedules = fake })

	create := httptest.NewRequest(http.MethodPost, "/api/chat/schedules", strings.NewReader(
		`{"name":"早报","prompt":"总结行情","scheduleKind":"weekdays","timeOfDay":"08:30","enabled":true}`))
	setTestIdentity(create, "demo@arloor.com")
	createRec := httptest.NewRecorder()
	server.ServeHTTP(createRec, create)
	if createRec.Code != http.StatusCreated {
		t.Fatalf("create status = %d body=%s", createRec.Code, createRec.Body.String())
	}

	run := httptest.NewRequest(http.MethodPost, "/api/chat/schedules/1/run", nil)
	setTestIdentity(run, "demo@arloor.com")
	runRec := httptest.NewRecorder()
	server.ServeHTTP(runRec, run)
	if runRec.Code != http.StatusAccepted || !strings.Contains(runRec.Body.String(), `"running"`) {
		t.Fatalf("run = %d %s", runRec.Code, runRec.Body.String())
	}

	missing := httptest.NewRequest(http.MethodPost, "/api/chat/schedules/9/run", nil)
	setTestIdentity(missing, "demo@arloor.com")
	missingRec := httptest.NewRecorder()
	server.ServeHTTP(missingRec, missing)
	if missingRec.Code != http.StatusNotFound {
		t.Fatalf("missing = %d %s", missingRec.Code, missingRec.Body.String())
	}
}

func TestRunScheduleErrors(t *testing.T) {
	tests := []struct {
		name   string
		err    error
		status int
		code   string
	}{
		{name: "requires Feishu bind", err: scheduletask.ErrNotBound, status: http.StatusConflict, code: "feishu_unbound"},
		{name: "rejects concurrent run", err: scheduletask.ErrAlreadyRunning, status: http.StatusConflict, code: "already_running"},
		{name: "requires Feishu channel", err: scheduletask.ErrFeishuUnavailable, status: http.StatusServiceUnavailable, code: "unavailable"},
	}
	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			fake := &fakeScheduleAPI{runNowE: tt.err}
			fake.tasks = map[int64]scheduletask.Task{
				1: {ID: 1, UserID: "demo@arloor.com", Name: "早报"},
			}
			server, _ := testServer(t, func(cfg *Config) { cfg.Schedules = fake })
			request := httptest.NewRequest(http.MethodPost, "/api/chat/schedules/1/run", nil)
			setTestIdentity(request, "demo@arloor.com")
			recorder := httptest.NewRecorder()
			server.ServeHTTP(recorder, request)
			if recorder.Code != tt.status || !strings.Contains(recorder.Body.String(), `"code":"`+tt.code+`"`) {
				t.Fatalf("response = %d %s", recorder.Code, recorder.Body.String())
			}
		})
	}
}
