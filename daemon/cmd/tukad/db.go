package main

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"os"
	"path/filepath"

	"github.com/arloor/tuka/daemon/internal/localdb"
)

func dbCommand(args []string) error {
	if len(args) == 0 {
		return errors.New("usage: tukad db status|keygen|encrypt|decrypt|verify|recover [--data-dir DIR] [--db-key-file FILE] [--json]")
	}
	fs := flag.NewFlagSet("db "+args[0], flag.ContinueOnError)
	dataDir := fs.String("data-dir", firstNonEmpty(os.Getenv("TUKA_DATA_DIR"), defaultAppDataDir()), "Tuka data directory")
	name := fs.String("db-key-file", os.Getenv("TUKA_DB_KEY_FILE"), "private key file")
	stdin := fs.Bool("db-key-stdin", false, "read desktop key envelope from stdin")
	out := fs.String("out", "", "new private key file")
	asJSON := fs.Bool("json", false, "machine-readable status")
	if err := fs.Parse(args[1:]); err != nil {
		return err
	}
	if fs.NArg() != 0 {
		return errors.New("unexpected db arguments")
	}
	if args[0] == "keygen" {
		if *out == "" {
			return errors.New("keygen requires --out")
		}
		if err := localdb.GenerateKey(*out); err != nil {
			return err
		}
		if *asJSON {
			fmt.Println(`{"created":true}`)
		}
		return nil
	}
	path := filepath.Join(*dataDir, "sessions", "tuka.db")
	if args[0] != "status" {
		l, err := localdb.Lock(path)
		if err != nil {
			return err
		}
		defer l.Close()
		var c localdb.Credentials
		if args[0] != "recover" {
			if *stdin {
				c, err = localdb.ReadCredentials(bufio.NewReader(os.Stdin))
			} else {
				c, err = localdb.ReadKeyFile(*name)
			}
			if err != nil {
				return err
			}
			defer clear(c.Key)
		}
		ctx := context.Background()
		switch args[0] {
		case "encrypt", "decrypt":
			err = localdb.Convert(ctx, path, c, args[0] == "encrypt")
		case "verify":
			err = localdb.Prepare(ctx, path, c, false, true)
		case "recover":
			err = localdb.Recover(path)
		default:
			return errors.New("unknown database command")
		}
		if err != nil {
			return err
		}
	}
	status, err := localdb.Status(path)
	if err != nil {
		return err
	}
	if *asJSON {
		return json.NewEncoder(os.Stdout).Encode(status)
	}
	fmt.Printf("Database: %s\nFormat: %s\nKey provider: %s\n", path, status.Format, status.Provider)
	return nil
}
