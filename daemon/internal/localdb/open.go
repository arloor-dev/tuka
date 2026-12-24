// Package localdb owns SQLCipher connections and offline database maintenance.
package localdb

import (
	"context"
	"database/sql"
	"database/sql/driver"
	"errors"
	"fmt"
	"net/url"
	"path/filepath"
	"strings"

	sqlite "github.com/mattn/go-sqlite3"
)

type Options struct {
	Path     string
	Key      []byte
	ReadOnly bool
	WAL      bool
	Existing bool
}

type connector struct {
	d   sqlite.SQLiteDriver
	uri string
}

func (c *connector) Driver() driver.Driver { return &c.d }
func (c *connector) Connect(ctx context.Context) (driver.Conn, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	return c.d.Open(c.uri)
}

func fileURI(path string) (string, error) {
	p, err := filepath.Abs(path)
	if err != nil {
		return "", err
	}
	p = filepath.ToSlash(p)
	if !strings.HasPrefix(p, "/") {
		p = "/" + p
	}
	return (&url.URL{Scheme: "file", Path: p}).String(), nil
}

// Open borrows Key until the last connection closes. Never put key material
// in a DSN: database/sql may create new connections long after startup.
func Open(ctx context.Context, o Options) (*sql.DB, error) {
	if o.Path == "" || o.Key != nil && len(o.Key) != 32 {
		return nil, errors.New("invalid database options")
	}
	uri, err := fileURI(o.Path)
	if err != nil {
		return nil, err
	}
	uri += "?_busy_timeout=5000&_foreign_keys=on&_synchronous=FULL"
	if o.ReadOnly {
		uri += "&mode=ro&_query_only=on"
	} else if o.Existing {
		uri += "&mode=rw"
	}
	c := &connector{uri: uri}
	c.d.CipherKey = o.Key
	c.d.ConnectHook = func(conn *sqlite.SQLiteConn) error {
		for _, q := range []string{"PRAGMA cipher_version", "SELECT count(*) FROM sqlite_schema", "PRAGMA cipher_status"} {
			rows, err := conn.Query(q, nil)
			if err != nil {
				return err
			}
			v := make([]driver.Value, 1)
			err = rows.Next(v)
			rows.Close()
			if err != nil {
				return fmt.Errorf("SQLCipher connection validation failed: %w", err)
			}
			if q == "PRAGMA cipher_version" && !strings.HasPrefix(fmt.Sprint(v[0]), "4.") {
				return errors.New("SQLCipher 4 required")
			}
			if q == "PRAGMA cipher_status" && (fmt.Sprint(v[0]) == "1") != (o.Key != nil) {
				return errors.New("unexpected SQLCipher encryption state")
			}
		}
		if o.WAL && !o.ReadOnly {
			_, err := conn.Exec("PRAGMA journal_mode=WAL", nil)
			return err
		}
		return nil
	}
	db := sql.OpenDB(c)
	db.SetMaxOpenConns(1)
	if err = db.PingContext(ctx); err != nil {
		db.Close()
		return nil, err
	}
	return db, nil
}
