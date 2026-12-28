package native

/*
#include <stdint.h>
#include <stdbool.h>
#include <stddef.h>
typedef struct {
    uint32_t message, part, width, id, name, kind, flags, source;
} TukaHistoryPart;
extern int32_t tuka_history_align(TukaHistoryPart*,size_t,bool);
*/
import "C"

import (
	"errors"
	"unsafe"
)

// HistoryPart identifies a call or receipt, not its payload. ID and Name are
// per-request ordinals. Source is one-based, zero means a missing receipt.
type HistoryPart struct {
	Message, Part, Width, ID, Name, Kind uint32
	Flags, Source                        uint32
}

const (
	HistoryCall uint32 = iota + 1
	HistoryResult
	HistoryAborted
)
const (
	HistoryRemove uint32 = 1 << iota
	HistoryRecover
	HistoryAppend
)

func AlignHistory(items []HistoryPart, signed bool) (bool, error) {
	if len(items) == 0 {
		return false, nil
	}
	if unsafe.Sizeof(HistoryPart{}) != C.sizeof_TukaHistoryPart {
		return false, errors.New("tuka-harness: history ABI mismatch")
	}
	status := C.tuka_history_align((*C.TukaHistoryPart)(unsafe.Pointer(unsafe.SliceData(items))), C.size_t(len(items)), C.bool(signed))
	if status < 0 {
		return false, errors.New("tuka-harness: invalid history positions")
	}
	return status != 0, nil
}
