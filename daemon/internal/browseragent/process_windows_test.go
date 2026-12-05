//go:build windows

package browseragent

import (
	"os/exec"
	"testing"
)

func TestConfigureWindowsBrowserWindowVisibility(t *testing.T) {
	for _, headed := range []bool{true, false} {
		cmd := exec.Command("msedge.exe")
		configureBrowserProcess(cmd, headed)
		if got := cmd.SysProcAttr.HideWindow; got == headed {
			t.Errorf("headed=%v: HideWindow = %v, want %v", headed, got, !headed)
		}
	}
	cmd := exec.Command("agent-browser.exe")
	configureCLICommand(cmd)
	if !cmd.SysProcAttr.HideWindow {
		t.Fatal("agent-browser CLI should retain HideWindow")
	}
}
