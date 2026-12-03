package main

// #include <stdlib.h>
import "C"

import (
	"bytes"
	"go/format"
	"os"
	"path/filepath"
	"runtime"
	"runtime/debug"
	"sort"
	"strings"
	"sync"
	"sync/atomic"
	"unsafe"

	cueformat "cuelang.org/go/cue/format"
	"github.com/bazelbuild/buildtools/build"
	jsonnetfmt "github.com/google/go-jsonnet/formatter"
	"github.com/hashicorp/hcl/v2"
	"github.com/hashicorp/hcl/v2/hclwrite"
	"github.com/open-policy-agent/opa/v1/ast"
	opaformat "github.com/open-policy-agent/opa/v1/format"
	"mvdan.cc/sh/v3/syntax"
)

func init() {
	// Formatting allocates short-lived ASTs over a small live heap (~5 MB),
	// causing default GOGC=100 to trigger dozens of GC cycles during a batch
	// run. Raise the target unless the caller explicitly configured GOGC.
	if os.Getenv("GOGC") == "" {
		debug.SetGCPercent(400)
	}
}

func borrowCBytes(ptr *C.char, length C.size_t) []byte {
	if ptr == nil || length == 0 {
		return nil
	}
	return unsafe.Slice((*byte)(unsafe.Pointer(ptr)), int(length))
}

func formatBatch(
	sources **C.char,
	lengths *C.size_t,
	count C.size_t,
	errsOut ***C.char,
	newWorker func() func([]byte) ([]byte, error),
) **C.char {
	if errsOut != nil {
		*errsOut = nil
	}
	n := int(count)
	if n <= 0 {
		return nil
	}

	ptrSize := C.size_t(unsafe.Sizeof(unsafe.Pointer(nil)))
	cResults := C.calloc(count, ptrSize)
	if cResults == nil {
		return nil
	}
	cResultsSlice := unsafe.Slice((**C.char)(cResults), n)

	sourcesSlice := unsafe.Slice(sources, n)
	lengthsSlice := unsafe.Slice(lengths, n)

	if n == 1 {
		src := borrowCBytes(sourcesSlice[0], lengthsSlice[0])
		formatOne := newWorker()
		formatted, err := formatOne(src)
		if err != nil {
			if errsOut != nil {
				cErrs := C.calloc(count, ptrSize)
				if cErrs == nil {
					FreeStringArray((**C.char)(cResults), count)
					return nil
				}
				cErrsSlice := unsafe.Slice((**C.char)(cErrs), n)
				cErrsSlice[0] = C.CString(err.Error())
				*errsOut = (**C.char)(cErrs)
			}
			return (**C.char)(cResults)
		}
		if !bytes.Equal(formatted, src) {
			cResultsSlice[0] = C.CString(string(formatted))
		}
		return (**C.char)(cResults)
	}

	// Schedule largest files first (LPT) using already-known byte lengths so
	// large inputs start immediately without tail-latency stragglers.
	order := make([]int, n)
	for i := range order {
		order[i] = i
	}
	sort.Slice(order, func(a, b int) bool {
		return lengthsSlice[order[a]] > lengthsSlice[order[b]]
	})

	changed := make([][]byte, n)
	errs := make([]error, n)

	workers := runtime.GOMAXPROCS(0)
	if workers > n {
		workers = n
	}
	if workers < 1 {
		workers = 1
	}

	var nextIdx atomic.Int64
	runWorker := func() {
		formatOne := newWorker()
		for {
			pos := int(nextIdx.Add(1) - 1)
			if pos >= n {
				return
			}
			i := order[pos]
			src := borrowCBytes(sourcesSlice[i], lengthsSlice[i])
			formatted, err := formatOne(src)
			if err != nil {
				errs[i] = err
				continue
			}
			if !bytes.Equal(formatted, src) {
				// Copy out so worker-local buffers (e.g. Shell's bytes.Buffer)
				// can be safely reused on the next file.
				cp := make([]byte, len(formatted))
				copy(cp, formatted)
				changed[i] = cp
			}
		}
	}

	var wg sync.WaitGroup
	for w := 1; w < workers; w++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			runWorker()
		}()
	}
	runWorker()
	wg.Wait()

	var cErrs unsafe.Pointer
	var cErrsSlice []*C.char

	for i := 0; i < n; i++ {
		if errs[i] != nil {
			if errsOut != nil {
				if cErrs == nil {
					cErrs = C.calloc(count, ptrSize)
					if cErrs == nil {
						FreeStringArray((**C.char)(cResults), count)
						return nil
					}
					cErrsSlice = unsafe.Slice((**C.char)(cErrs), n)
				}
				cErrsSlice[i] = C.CString(errs[i].Error())
			}
			continue
		}
		if changed[i] != nil {
			cResultsSlice[i] = C.CString(string(changed[i]))
		}
	}

	if errsOut != nil && cErrs != nil {
		*errsOut = (**C.char)(cErrs)
	}

	return (**C.char)(cResults)
}

func formatHclSource(src []byte) ([]byte, error) {
	if _, diags := hclwrite.ParseConfig(src, "", hcl.Pos{Line: 1, Column: 1}); diags.HasErrors() {
		return nil, diags
	}
	return hclwrite.Format(src), nil
}

//export FormatShell
func FormatShell(source *C.char, sourceLen C.size_t, indent C.uint, errOut **C.char) *C.char {
	src := borrowCBytes(source, sourceLen)

	parser := syntax.NewParser()
	file, err := parser.Parse(bytes.NewReader(src), "")
	if err != nil {
		setErrOut(errOut, err)
		return nil
	}

	var buf bytes.Buffer
	printer := syntax.NewPrinter(syntax.Indent(uint(indent)))
	if err := printer.Print(&buf, file); err != nil {
		setErrOut(errOut, err)
		return nil
	}

	return C.CString(buf.String())
}

//export FormatShellBatch
func FormatShellBatch(sources **C.char, lengths *C.size_t, count C.size_t, indent C.uint, errsOut ***C.char) **C.char {
	return formatBatch(sources, lengths, count, errsOut, func() func([]byte) ([]byte, error) {
		parser := syntax.NewParser()
		printer := syntax.NewPrinter(syntax.Indent(uint(indent)))
		var reader bytes.Reader
		var buf bytes.Buffer
		return func(src []byte) ([]byte, error) {
			reader.Reset(src)
			file, err := parser.Parse(&reader, "")
			if err != nil {
				return nil, err
			}
			buf.Reset()
			if err := printer.Print(&buf, file); err != nil {
				return nil, err
			}
			return buf.Bytes(), nil
		}
	})
}

//export FreeString
func FreeString(str *C.char) {
	if str != nil {
		C.free(unsafe.Pointer(str))
	}
}

//export FreeStringArray
func FreeStringArray(arr **C.char, count C.size_t) {
	if arr == nil {
		return
	}
	slice := unsafe.Slice(arr, int(count))
	for _, ptr := range slice {
		if ptr != nil {
			C.free(unsafe.Pointer(ptr))
		}
	}
	C.free(unsafe.Pointer(arr))
}

//export FormatGo
func FormatGo(source *C.char, sourceLen C.size_t, errOut **C.char) *C.char {
	src := borrowCBytes(source, sourceLen)

	formatted, err := format.Source(src)
	if err != nil {
		setErrOut(errOut, err)
		return nil
	}

	return C.CString(string(formatted))
}

//export FormatGoBatch
func FormatGoBatch(sources **C.char, lengths *C.size_t, count C.size_t, errsOut ***C.char) **C.char {
	return formatBatch(sources, lengths, count, errsOut, func() func([]byte) ([]byte, error) {
		return format.Source
	})
}

//export FormatHcl
func FormatHcl(source *C.char, sourceLen C.size_t, errOut **C.char) *C.char {
	src := borrowCBytes(source, sourceLen)

	formatted, err := formatHclSource(src)
	if err != nil {
		setErrOut(errOut, err)
		return nil
	}

	return C.CString(string(formatted))
}

//export FormatHclBatch
func FormatHclBatch(sources **C.char, lengths *C.size_t, count C.size_t, errsOut ***C.char) **C.char {
	return formatBatch(sources, lengths, count, errsOut, func() func([]byte) ([]byte, error) {
		return formatHclSource
	})
}

func setErrOut(errOut **C.char, err error) {
	if errOut != nil && err != nil {
		*errOut = C.CString(err.Error())
	}
}

//export FormatStarlark
func FormatStarlark(source *C.char, sourceLen C.size_t, filename *C.char, filenameLen C.size_t, errOut **C.char) *C.char {
	goSource := C.GoBytes(unsafe.Pointer(source), C.int(sourceLen))
	goFilename := string(C.GoBytes(unsafe.Pointer(filename), C.int(filenameLen)))

	base := filepath.Base(goFilename)
	var (
		file *build.File
		err  error
	)
	switch {
	case base == "BUILD" || base == "BUILD.bazel" || strings.HasPrefix(base, "BUILD."):
		file, err = build.ParseBuild(goFilename, goSource)
	case base == "WORKSPACE" || base == "WORKSPACE.bazel" || strings.HasPrefix(base, "WORKSPACE."):
		file, err = build.ParseWorkspace(goFilename, goSource)
	case base == "MODULE.bazel":
		file, err = build.ParseModule(goFilename, goSource)
	case strings.HasSuffix(base, ".bzl"):
		file, err = build.ParseBzl(goFilename, goSource)
	default:
		file, err = build.ParseDefault(goFilename, goSource)
	}
	if err != nil {
		setErrOut(errOut, err)
		return nil
	}

	return C.CString(string(build.Format(file)))
}

//export FormatCue
func FormatCue(source *C.char, sourceLen C.size_t, useTabs C.uint, indentWidth C.uint, errOut **C.char) *C.char {
	goSource := C.GoBytes(unsafe.Pointer(source), C.int(sourceLen))

	var opt cueformat.Option
	if useTabs != 0 {
		opt = cueformat.Indent("\t")
	} else {
		width := int(indentWidth)
		if width <= 0 {
			width = 4
		}
		opt = cueformat.Indent(strings.Repeat(" ", width))
	}

	formatted, err := cueformat.Source(goSource, opt)
	if err != nil {
		setErrOut(errOut, err)
		return nil
	}

	return C.CString(string(formatted))
}

//export FormatJsonnet
func FormatJsonnet(source *C.char, sourceLen C.size_t, filename *C.char, filenameLen C.size_t, indentWidth C.uint, errOut **C.char) *C.char {
	goSource := string(C.GoBytes(unsafe.Pointer(source), C.int(sourceLen)))
	goFilename := string(C.GoBytes(unsafe.Pointer(filename), C.int(filenameLen)))

	opts := jsonnetfmt.DefaultOptions()
	if indentWidth > 0 {
		opts.Indent = int(indentWidth)
	}

	formatted, err := jsonnetfmt.Format(goFilename, goSource, opts)
	if err != nil {
		setErrOut(errOut, err)
		return nil
	}

	return C.CString(formatted)
}

//export FormatRego
func FormatRego(source *C.char, sourceLen C.size_t, filename *C.char, filenameLen C.size_t, errOut **C.char) *C.char {
	goSource := C.GoBytes(unsafe.Pointer(source), C.int(sourceLen))
	goFilename := string(C.GoBytes(unsafe.Pointer(filename), C.int(filenameLen)))

	formatted, err := opaformat.SourceWithOpts(goFilename, goSource, opaformat.Opts{
		RegoVersion:   ast.RegoV1,
		ParserOptions: &ast.ParserOptions{RegoVersion: ast.RegoV1},
	})
	if err != nil {
		// Fall back to Rego v0 syntax for legacy policies.
		formattedV0, errV0 := opaformat.SourceWithOpts(goFilename, goSource, opaformat.Opts{
			RegoVersion:   ast.RegoV0,
			ParserOptions: &ast.ParserOptions{RegoVersion: ast.RegoV0},
		})
		if errV0 != nil {
			setErrOut(errOut, err)
			return nil
		}
		formatted = formattedV0
	}

	return C.CString(string(formatted))
}

func main() {}
