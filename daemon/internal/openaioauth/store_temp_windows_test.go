package openaioauth

import (
	"os"
	"testing"
	"unsafe"

	"golang.org/x/sys/windows"
)

func assertPrivateStore(t *testing.T, path string) {
	t.Helper()
	sd, err := windows.GetNamedSecurityInfo(path, windows.SE_FILE_OBJECT, windows.DACL_SECURITY_INFORMATION)
	if err != nil {
		t.Fatalf("read store DACL: %v", err)
	}
	control, _, err := sd.Control()
	if err != nil || control&windows.SE_DACL_PROTECTED == 0 {
		t.Fatalf("store DACL must not inherit permissions: control=%#x, err=%v", control, err)
	}
	dacl, _, err := sd.DACL()
	if err != nil || dacl == nil || dacl.AceCount != 1 {
		t.Fatalf("store must have exactly one access entry: DACL=%v, err=%v", dacl, err)
	}
	var ace *windows.ACCESS_ALLOWED_ACE
	if err := windows.GetAce(dacl, 0, &ace); err != nil {
		t.Fatal(err)
	}
	me, err := windows.GetCurrentProcessToken().GetTokenUser()
	if err != nil {
		t.Fatal(err)
	}
	const readWrite = windows.FILE_GENERIC_READ | windows.FILE_GENERIC_WRITE
	if ace.Header.AceType != windows.ACCESS_ALLOWED_ACE_TYPE || ace.Mask&readWrite != readWrite ||
		!(*windows.SID)(unsafe.Pointer(&ace.SidStart)).Equals(me.User.Sid) {
		t.Fatal("store must grant read/write access to the current user only")
	}
}

func TestSaveRecordReplacesLegacyWindowsACL(t *testing.T) {
	dir := t.TempDir()
	path := DefaultStorePath(dir)
	// Old versions created the file with the parent's default ACL.
	if err := os.WriteFile(path, []byte(`{"clientId":"legacy"}`), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := SaveRecord(path, Record{ClientID: "updated"}); err != nil {
		t.Fatal(err)
	}
	assertPrivateStore(t, path)
	rec, err := LoadRecord(path)
	if err != nil || rec.ClientID != "updated" {
		t.Fatalf("client_id was not replaced: %q, %v", rec.ClientID, err)
	}
}
