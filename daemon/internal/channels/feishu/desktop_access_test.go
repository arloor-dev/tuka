package feishu

import (
	"context"
	"io"
	"log/slog"
	"strings"
	"testing"

	channeltypes "github.com/larksuite/oapi-sdk-go/v3/channel/types"
)

func TestStrictDesktopAccessBlocksUnboundDMAndUnlistedGroups(t *testing.T) {
	outbound := &recordingOutbound{}
	var bindRequestedCode string
	plugin := &Plugin{
		outboundChannel: outbound,
		allowedGroups:   map[string]struct{}{"oc_allowed_group": {}},
		cfg: Config{
			Logger:       slog.New(slog.NewTextHandler(io.Discard, nil)),
			StrictAccess: true,
			Binder:       &fakeBinder{url: "K9M2PQ"},
			OnBindRequest: func(_ string, code string) {
				bindRequestedCode = code
			},
		},
	}

	// 1. Unbound private DM normal message is rejected with pairing instructions.
	dm := &channeltypes.NormalizedMessage{
		ChatID: "oc_dm", ChatType: "p2p", MessageID: "om_1", Content: "帮我运行 ls", UserID: "ou_stranger",
	}
	if err := plugin.handleMessage(context.Background(), dm); err != nil {
		t.Fatal(err)
	}
	if len(outbound.sent) != 1 || !strings.Contains(outbound.sent[0].Text, "/bind") {
		t.Fatalf("expected pairing refusal notice, got %#v", outbound.sent)
	}

	// 2. Unbound private DM /bind returns 6-character pairing code and notifies desktop.
	bindMsg := &channeltypes.NormalizedMessage{
		ChatID: "oc_dm", ChatType: "p2p", MessageID: "om_2", Content: "/bind", UserID: "ou_stranger",
	}
	if err := plugin.handleMessage(context.Background(), bindMsg); err != nil {
		t.Fatal(err)
	}
	if bindRequestedCode != "K9M2PQ" {
		t.Fatalf("bindRequestedCode = %q, want K9M2PQ", bindRequestedCode)
	}
	if len(outbound.sent) != 2 || !strings.Contains(outbound.sent[1].Text, "K9M2PQ") {
		t.Fatalf("expected pairing code reply, got %#v", outbound.sent)
	}

	// 3. Unlisted group message is silently ignored.
	unlistedGroup := &channeltypes.NormalizedMessage{
		ChatID: "oc_random_group", ChatType: "group", MessageID: "om_3", Content: "hello", UserID: "ou_other",
	}
	if err := plugin.handleMessage(context.Background(), unlistedGroup); err != nil {
		t.Fatal(err)
	}
	if len(outbound.sent) != 2 {
		t.Fatalf("expected unlisted group to be ignored, got %#v", outbound.sent)
	}
}
