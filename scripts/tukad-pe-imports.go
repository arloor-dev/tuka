// Command tukad-pe-imports lists the DLLs referenced by the named imports in
// tukad.exe. Zig's PE reader cannot inspect long COFF debug section names in
// a mixed Rust/Go executable with an empty COFF symbol table.
package main

import (
	"debug/pe"
	"fmt"
	"log"
	"maps"
	"os"
	"slices"
	"strings"
)

func main() {
	if len(os.Args) != 2 {
		log.Fatal("expected one PE file")
	}
	f, err := pe.Open(os.Args[1])
	if err != nil {
		log.Fatal(err)
	}
	defer f.Close()
	if f.Machine != pe.IMAGE_FILE_MACHINE_AMD64 {
		log.Fatal("unexpected PE architecture")
	}
	symbols, err := f.ImportedSymbols()
	if err != nil {
		log.Fatal(err)
	}
	dlls := make(map[string]bool)
	for _, s := range symbols {
		_, dll, ok := strings.Cut(s, ":")
		if !ok || dll == "" {
			log.Fatal("malformed PE import")
		}
		dlls[dll] = true
	}
	for _, name := range slices.Sorted(maps.Keys(dlls)) {
		fmt.Println(name)
	}
}
