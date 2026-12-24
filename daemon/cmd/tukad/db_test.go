package main

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/arloor/tuka/daemon/internal/localdb"
)

func TestDatabaseCommands(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "sessions", "tuka.db")
	key := filepath.Join(t.TempDir(), "database.key")
	t.Setenv("TUKA_DATA_DIR", dir)
	t.Setenv("TUKA_DB_KEY_FILE", key)
	if err := dbCommand([]string{"status", "--json"}); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(path); !os.IsNotExist(err) {
		t.Fatal("status created a database")
	}
	if err := dbCommand([]string{"keygen", "--out", key}); err != nil {
		t.Fatal(err)
	}
	lock, err := localdb.Lock(path)
	if err != nil {
		t.Fatal(err)
	}
	defer lock.Close()
	if err = localdb.Prepare(t.Context(), path, localdb.Credentials{}, true, false); err != nil {
		t.Fatal(err)
	}
	if err = dbCommand([]string{"encrypt"}); err == nil {
		t.Fatal("converted a live database")
	}
	lock.Close()
	for _, op := range []string{"encrypt", "verify", "recover", "decrypt"} {
		if err = dbCommand([]string{op, "--json"}); err != nil {
			t.Fatal(op, err)
		}
	}
	if err = dbCommand([]string{"verify", "--db-key-file", ""}); err != nil {
		t.Fatal(err)
	}
}
