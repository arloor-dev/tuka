package localdb

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
)

type migration struct {
	Phase  string   `json:"phase"`
	Before Metadata `json:"before"`
	After  Metadata `json:"after"`
}

func (m *migration) persist(path, phase string) error {
	m.Phase = phase
	return store(journal(path), m)
}

func cleanSidecars(path string) error {
	return errors.Join(erase(path+"-wal"), erase(path+"-shm"), erase(path+"-journal"))
}

// Recover must run with the lifetime database lock held. No application
// writers are allowed until the durable commit record and cleanup complete.
func Recover(path string) error {
	b, err := os.ReadFile(journal(path))
	if os.IsNotExist(err) {
		if exists(path+".pre-migration") || exists(path+".migrating") || exists(path+".migrating-journal") || exists(path+".migrating-shm") || exists(path+".migrating-wal") {
			return errors.New("unexpected database backup; inspect manually")
		}
		return nil
	}
	if err != nil {
		return err
	}
	var m migration
	if json.Unmarshal(b, &m) != nil || !m.After.valid() || m.Before.Format == m.After.Format ||
		(!m.Before.valid() && m.Before != (Metadata{Version: 1, Format: "new"})) {
		return errors.New("invalid migration record")
	}
	backup, tmp := path+".pre-migration", path+".migrating"
	switch m.Phase {
	case "committed":
		if current, err := Status(path); err != nil || current != m.After {
			return errors.New("committed database missing or inconsistent; preserving backup")
		}
		if err = erase(backup); err != nil {
			return fmt.Errorf("database committed, backup cleanup failed: %w", err)
		}
	case "preparing", "exporting", "checking", "verified", "switching", "validating":
		if exists(backup) {
			if m.Before.Format == "new" || (m.Phase != "switching" && m.Phase != "validating") {
				return errors.New("unexpected migration backup; inspect manually")
			}
			if err = cleanSidecars(path); err != nil {
				return err
			}
			if err = move(backup, path); err != nil {
				return err
			}
		} else if m.Before.Format == "new" {
			// A first-time creation never has a backup. A published, valid
			// database is retained, including if we crashed before writing metadata.
			if exists(path) {
				if err = store(metaFile(path), m.After); err != nil {
					return err
				}
			}
		} else if !exists(path) {
			return errors.New("database and migration backup missing")
		}
		if m.Before.Format != "new" {
			if err = store(metaFile(path), m.Before); err != nil {
				return err
			}
		}
	default:
		return errors.New("unknown migration state")
	}
	if err = errors.Join(erase(tmp), cleanSidecars(tmp)); err != nil {
		return err
	}
	if err = syncDir(filepath.Dir(path)); err != nil {
		return err
	}
	if err = erase(journal(path)); err != nil {
		return err
	}
	return syncDir(filepath.Dir(path))
}

func validateCredentials(m Metadata, c Credentials) error {
	if m.Format == "sqlcipher4" {
		if len(c.Key) != 32 {
			return errors.New("database is locked; provide database key")
		}
		if c.ID != "" && c.ID != m.ID {
			return errors.New("wrong database ID")
		}
	} else if c.Key != nil {
		return errors.New("plaintext database; run tukad db encrypt first")
	}
	return nil
}

// Prepare opens no listeners. The caller owns the lock until all pools close.
func Prepare(ctx context.Context, path string, c Credentials, create, full bool) error {
	if err := Recover(path); err != nil {
		return err
	}
	m, err := Status(path)
	if err != nil {
		return err
	}
	if m.Format == "new" {
		if !create {
			return errors.New("database missing")
		}
		return convert(ctx, path, m, c.metadata(), nil, c.Key)
	}
	if err = validateCredentials(m, c); err != nil {
		return err
	}
	return verify(ctx, path, m, c.Key, full)
}

func Convert(ctx context.Context, path string, c Credentials, encrypt bool) error {
	if len(c.Key) != 32 {
		return errors.New("a 32-byte database key is required")
	}
	if err := Recover(path); err != nil {
		return err
	}
	m, err := Status(path)
	if err != nil {
		return err
	}
	if encrypt {
		if m.Format != "plain" {
			return errors.New("expected existing plaintext database")
		}
		return convert(ctx, path, m, c.metadata(), nil, c.Key)
	}
	if m.Format != "sqlcipher4" {
		return errors.New("expected existing encrypted database")
	}
	if err = validateCredentials(m, c); err != nil {
		return err
	}
	return convert(ctx, path, m, Credentials{}.metadata(), c.Key, nil)
}

func preflight(ctx context.Context, path string, m Metadata, key []byte) error {
	var size uint64
	for _, p := range []string{path, path + "-wal"} {
		if st, err := os.Stat(p); err == nil {
			size += uint64(st.Size())
		} else if !os.IsNotExist(err) {
			return err
		}
	}
	free, err := available(filepath.Dir(path))
	if err != nil {
		return err
	}
	if free < size+size/2+(128<<20) {
		return errors.New("insufficient disk space for migration")
	}
	db, err := Open(ctx, Options{Path: path, Key: key, Existing: true})
	if err != nil {
		return err
	}
	defer db.Close()
	if err = check(ctx, db, key, m, true); err != nil {
		return err
	}
	var busy, total, done int
	if err = db.QueryRowContext(ctx, "PRAGMA wal_checkpoint(TRUNCATE)").Scan(&busy, &total, &done); err != nil {
		return err
	}
	if busy != 0 || total != done {
		return errors.New("WAL checkpoint busy")
	}
	return nil
}

func setIdentity(ctx context.Context, path string, m Metadata, key []byte) error {
	db, err := Open(ctx, Options{Path: path, Key: key, Existing: true})
	if err != nil {
		return err
	}
	defer db.Close()
	if key == nil {
		var version int
		if err = db.QueryRowContext(ctx, "PRAGMA user_version").Scan(&version); err != nil {
			return err
		}
		_, err = db.ExecContext(ctx, fmt.Sprintf("DROP TABLE IF EXISTS tuka_encryption; PRAGMA user_version=%d", version))
		return err
	}
	if _, err = db.ExecContext(ctx, "CREATE TABLE tuka_encryption(version INTEGER PRIMARY KEY, database_id TEXT NOT NULL)"); err != nil {
		return err
	}
	_, err = db.ExecContext(ctx, "INSERT INTO tuka_encryption VALUES (1,?)", m.ID)
	return err
}

func convert(ctx context.Context, path string, before, after Metadata, from, to []byte) (err error) {
	if !after.valid() {
		return errors.New("invalid target database metadata")
	}
	m := migration{Before: before, After: after}
	if before.Format != "new" {
		if err = preflight(ctx, path, before, from); err != nil {
			return err
		}
	}
	if err = m.persist(path, "preparing"); err != nil {
		return err
	}
	defer func() {
		if err != nil {
			err = errors.Join(err, Recover(path))
		}
	}()
	tmp := path + ".migrating"
	if err = m.persist(path, "exporting"); err != nil {
		return err
	}
	if before.Format == "new" {
		if err = writeNew(tmp, nil); err != nil {
			return err
		}
	} else if err = Snapshot(ctx, path, tmp, from, to); err != nil {
		return err
	}
	if err = setIdentity(ctx, tmp, after, to); err != nil {
		return err
	}
	if err = m.persist(path, "checking"); err != nil {
		return err
	}
	if err = verify(ctx, tmp, after, to, true); err != nil {
		return err
	}
	if before.Format != "new" {
		if err = compare(ctx, path, tmp, from, to); err != nil {
			return err
		}
	}
	if err = m.persist(path, "verified"); err != nil {
		return err
	}
	if err = cleanSidecars(tmp); err != nil {
		return err
	}
	if err = m.persist(path, "switching"); err != nil {
		return err
	}
	if before.Format != "new" {
		if err = cleanSidecars(path); err != nil {
			return err
		}
		if err = move(path, path+".pre-migration"); err != nil {
			return err
		}
	}
	if err = move(tmp, path); err != nil {
		return err
	}
	if err = m.persist(path, "validating"); err != nil {
		return err
	}
	if err = verify(ctx, path, after, to, true); err != nil {
		return err
	}
	if err = store(metaFile(path), after); err != nil {
		return err
	}
	if err = m.persist(path, "committed"); err != nil {
		return err
	}
	return Recover(path)
}
