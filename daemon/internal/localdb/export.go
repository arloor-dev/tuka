package localdb

import (
	"bytes"
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"fmt"
	"os"
	"strings"
)

// Snapshot opens a fresh destination, attaches the source read-only and
// exports inside one transaction, including any still-live WAL frames.
func Snapshot(ctx context.Context, src, dst string, from, to []byte) (err error) {
	if from != nil && len(from) != 32 {
		return errors.New("invalid source key")
	}
	uri, err := fileURI(src)
	if err != nil {
		return err
	}
	if err = writeNew(dst, nil); err != nil {
		return err
	}
	db, err := Open(ctx, Options{Path: dst, Key: to, Existing: true})
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, db.Close()) }()
	var key string
	if from != nil {
		key = "x'" + hex.EncodeToString(from) + "'"
	}
	if _, err = db.ExecContext(ctx, "ATTACH DATABASE ? AS original KEY ?", uri+"?mode=ro", key); err != nil {
		return fmt.Errorf("attach source: %w", err)
	}
	tx, err := db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if _, err = tx.ExecContext(ctx, "SELECT sqlcipher_export('main','original')"); err != nil {
		return fmt.Errorf("export database: %w", err)
	}
	for _, name := range []string{"user_version", "application_id"} {
		var n int64
		if err = tx.QueryRowContext(ctx, "PRAGMA original."+name).Scan(&n); err != nil {
			return err
		}
		if _, err = tx.ExecContext(ctx, fmt.Sprintf("PRAGMA main.%s=%d", name, n)); err != nil {
			return err
		}
	}
	if err = tx.Commit(); err != nil {
		return err
	}
	_, err = db.ExecContext(ctx, "DETACH DATABASE original")
	return err
}

func check(ctx context.Context, db *sql.DB, key []byte, m Metadata, full bool) error {
	if m.Format == "sqlcipher4" {
		var id string
		if err := db.QueryRowContext(ctx, "SELECT database_id FROM tuka_encryption WHERE version=1").Scan(&id); err != nil || id != m.ID || key == nil {
			return errors.New("database identity mismatch")
		}
	} else if key != nil {
		return errors.New("plaintext database; run tukad db encrypt first")
	}
	if !full {
		return nil
	}
	var result string
	if err := db.QueryRowContext(ctx, "PRAGMA integrity_check").Scan(&result); err != nil || result != "ok" {
		return errors.New("database integrity check failed")
	}
	if key != nil {
		if err := db.QueryRowContext(ctx, "PRAGMA cipher_integrity_check").Scan(&result); !errors.Is(err, sql.ErrNoRows) {
			return errors.New("database page authentication failed")
		}
	}
	return nil
}
func verify(ctx context.Context, path string, m Metadata, key []byte, full bool) error {
	db, err := Open(ctx, Options{Path: path, Key: key, ReadOnly: true})
	if err != nil {
		return fmt.Errorf("database unreadable, check key or file integrity: %w", err)
	}
	defer db.Close()
	return check(ctx, db, key, m, full)
}

// Fingerprint the raw SQLite storage classes, never the driver's parsed
// time.Time values. Stream rows so large event histories stay bounded.
func fingerprint(ctx context.Context, path string, key []byte) ([]byte, error) {
	db, err := Open(ctx, Options{Path: path, Key: key, ReadOnly: true})
	if err != nil {
		return nil, err
	}
	defer db.Close()
	h := sha256.New()
	digest := func(query string) error {
		rows, err := db.QueryContext(ctx, query)
		if err != nil {
			return err
		}
		defer rows.Close()
		cols, err := rows.Columns()
		if err != nil {
			return err
		}
		data := make([]sql.RawBytes, len(cols))
		args := make([]any, len(cols))
		for i := range data {
			args[i] = &data[i]
		}
		var count uint64
		for rows.Next() {
			if err := rows.Scan(args...); err != nil {
				return err
			}
			for _, v := range data {
				binary.Write(h, binary.LittleEndian, uint64(len(v)))
				h.Write(v)
			}
			count++
		}
		binary.Write(h, binary.LittleEndian, count)
		return rows.Err()
	}
	for _, q := range []string{"PRAGMA user_version", "PRAGMA application_id", "PRAGMA foreign_key_check",
		"SELECT type,name,tbl_name,sql FROM sqlite_schema WHERE tbl_name!='tuka_encryption' AND name NOT LIKE 'sqlite_stat%' ORDER BY type,name"} {
		if err := digest(q); err != nil {
			return nil, err
		}
	}
	rows, err := db.QueryContext(ctx, "SELECT name FROM sqlite_schema WHERE type='table' AND name!='tuka_encryption' AND name NOT LIKE 'sqlite_stat%' ORDER BY name")
	if err != nil {
		return nil, err
	}
	var tables []string
	for rows.Next() {
		var name string
		if err = rows.Scan(&name); err != nil {
			rows.Close()
			return nil, err
		}
		tables = append(tables, name)
	}
	if err = rows.Err(); err != nil {
		return nil, err
	}
	for _, table := range tables {
		cols, err := db.QueryContext(ctx, "SELECT name,pk FROM pragma_table_info(?) ORDER BY cid", table)
		if err != nil {
			return nil, err
		}
		var fields, order []string
		for cols.Next() {
			var name string
			var pk int
			if err = cols.Scan(&name, &pk); err != nil {
				cols.Close()
				return nil, err
			}
			name = quote(name)
			fields = append(fields, "typeof("+name+")", "CASE WHEN typeof("+name+")='real' THEN printf('%!.26g',"+name+") ELSE CAST("+name+" AS BLOB) END")
			if pk > 0 {
				order = append(order, name)
			}
		}
		if err = cols.Err(); err != nil {
			return nil, err
		}
		if len(fields) == 0 {
			return nil, errors.New("unsupported table")
		}
		if len(order) == 0 {
			order = fields
		}
		if err = digest("SELECT " + strings.Join(fields, ",") + " FROM " + quote(table) + " ORDER BY " + strings.Join(order, ",")); err != nil {
			return nil, err
		}
	}
	return h.Sum(nil), nil
}
func quote(s string) string { return `"` + strings.ReplaceAll(s, `"`, `""`) + `"` }

func compare(ctx context.Context, path, tmp string, from, to []byte) error {
	a, err := fingerprint(ctx, path, from)
	if err != nil {
		return err
	}
	b, err := fingerprint(ctx, tmp, to)
	if err != nil {
		return err
	}
	if !bytes.Equal(a, b) {
		return errors.New("exported schema or row data differs")
	}
	f, err := os.OpenFile(tmp, os.O_RDWR, 0)
	if err != nil {
		return err
	}
	return errors.Join(f.Sync(), f.Close())
}
