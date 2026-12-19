package mcpclient

import (
	"context"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"testing"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"
)

// Simulate a launcher that passes its stdio pipes to a long-lived grandchild
// and exits immediately. A separate loopback socket verifies process exit.
func TestLauncherTree(t *testing.T) {
	switch os.Getenv("MCP_TREE_FIXTURE") {
	case "launcher":
		child := exec.Command(os.Args[0], "-test.run=^TestLauncherTree$")
		child.Env = append(os.Environ(), "MCP_TREE_FIXTURE=child")
		child.Stdin, child.Stdout = os.Stdin, os.Stdout
		if child.Start() != nil {
			os.Exit(2)
		}
		os.Exit(0)
	case "child":
		socket, err := net.DialTimeout("tcp", os.Getenv("MCP_TREE_SOCKET"), 2*time.Second)
		if err != nil {
			os.Exit(3)
		}
		ctx, cancel := context.WithTimeout(context.Background(), 12*time.Second)
		_ = mcp.NewServer(&mcp.Implementation{Name: "tree"}, nil).Run(ctx, &mcp.StdioTransport{})
		// Ignore the normal shutdown signal so only group / job cleanup can close the socket promptly.
		<-ctx.Done()
		cancel()
		socket.Close()
		os.Exit(0)
	}

	listener, err := net.ListenTCP("tcp4", &net.TCPAddr{IP: net.IPv4(127, 0, 0, 1)})
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	m := New(filepath.Join(t.TempDir(), "data"))
	defer m.Close(context.Background())
	cfg := ServerConfig{Command: exe, Args: []string{"-test.run=^TestLauncherTree$"}, Startup: 5, Env: map[string]string{"MCP_TREE_FIXTURE": "launcher", "MCP_TREE_SOCKET": listener.Addr().String()}}
	if err := m.Import(Import{Servers: map[string]Draft{"tree": {ServerConfig: cfg}}}); err != nil {
		t.Fatal(err)
	}
	v, err := m.Change(t.Context(), "tree", m.entries["tree"].record.Revision, "test", Action{Confirm: true})
	if err != nil || v.Error != "" {
		t.Fatal(v, err)
	}
	deadline := time.Now().Add(3 * time.Second)
	listener.SetDeadline(deadline)
	peer, err := listener.Accept()
	if err != nil {
		t.Fatal(err)
	}
	defer peer.Close()
	peer.SetReadDeadline(deadline)
	var buf [1]byte
	if _, err := peer.Read(buf[:]); err == nil || os.IsTimeout(err) {
		t.Fatal("grandchild still running", err)
	}
}
