package openaioauth

import (
	"crypto/rand"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"unsafe"

	"golang.org/x/sys/windows"
)

func createPrivateStoreTemp(dir string) (*os.File, error) {
	user, err := windows.GetCurrentProcessToken().GetTokenUser()
	if err != nil {
		return nil, fmt.Errorf("get current Windows user: %w", err)
	}
	// Install the protected DACL at creation time. Applying it after
	// CreateFile would allow inherited permissions to grant an early open.
	sd, err := windows.SecurityDescriptorFromString("D:P(A;;FA;;;" + user.User.Sid.String() + ")")
	if err != nil {
		return nil, fmt.Errorf("build private Windows DACL: %w", err)
	}
	sa := windows.SecurityAttributes{SecurityDescriptor: sd}
	sa.Length = uint32(unsafe.Sizeof(sa))
	path, err := filepath.Abs(filepath.Join(dir, ".tuka-openai-oauth-"+rand.Text()))
	if err != nil {
		return nil, err
	}
	// CreateFile needs extended syntax for paths beyond MAX_PATH.
	winPath := path
	if !strings.HasPrefix(path, `\\?\`) && !strings.HasPrefix(path, `\\.\`) {
		if tail, ok := strings.CutPrefix(path, `\\`); ok {
			winPath = `\\?\UNC\` + tail
		} else {
			winPath = `\\?\` + path
		}
	}
	name, err := windows.UTF16PtrFromString(winPath)
	if err != nil {
		return nil, err
	}
	h, err := windows.CreateFile(name, windows.GENERIC_READ|windows.GENERIC_WRITE, 0, &sa,
		windows.CREATE_NEW, windows.FILE_ATTRIBUTE_NORMAL, 0)
	if err != nil {
		return nil, fmt.Errorf("create file with private Windows DACL: %w", err)
	}
	f := os.NewFile(uintptr(h), path)
	var flags uint32
	err = windows.GetVolumeInformationByHandle(h, nil, 0, nil, nil, &flags, nil, 0)
	if err == nil && flags&windows.FILE_PERSISTENT_ACLS == 0 {
		err = errors.New("file system does not support persistent ACLs")
	}
	if err != nil {
		_ = f.Close()
		_ = os.Remove(path)
		return nil, fmt.Errorf("verify file system ACL support: %w", err)
	}
	return f, nil
}
