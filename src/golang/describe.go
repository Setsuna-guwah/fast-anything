// Go side of fast-anything's scan: reads the module with go/parser and describes every function.
// The CLI runs it as  go run describe.go <module root> <out.json>. Not meant to be run by hand.
package main

import (
	"bufio"
	"encoding/json"
	"go/ast"
	"go/parser"
	"go/token"
	"go/types"
	"io/fs"
	"os"
	"path/filepath"
	"regexp"
	"strings"
)

type Param struct {
	Name       string `json:"name"`
	Annotation string `json:"annotation"`
}

type Fn struct {
	Symbol   string   `json:"symbol"`
	Package  string   `json:"package"`
	PkgName  string   `json:"pkg_name"`
	Path     string   `json:"path"`
	Name     string   `json:"name"`
	Line     int      `json:"line"`
	EndLine  int      `json:"end_line"`
	Params   []Param  `json:"params"`
	Returns  *string  `json:"returns"`
	Blockers []string `json:"blockers"`
	Warnings []string `json:"warnings"`
	Calls    []string `json:"calls"`
	Source   string   `json:"source"`
}

var ioPkgs = map[string]bool{"os": true, "io": true, "bufio": true, "net": true, "http": true, "ioutil": true, "exec": true, "syscall": true, "log": true, "slog": true, "sql": true}
var basic = map[string]bool{"int": true, "int8": true, "int16": true, "int32": true, "int64": true, "uint": true, "uint8": true, "uint16": true,
	"uint32": true, "uint64": true, "float32": true, "float64": true, "string": true, "bool": true, "byte": true, "rune": true}
var arrayRe = regexp.MustCompile(`^\[\d+\]`)

func supported(t string) bool {
	switch {
	case basic[t]:
		return true
	case strings.HasPrefix(t, "[]"):
		return supported(t[2:])
	case arrayRe.MatchString(t):
		return supported(arrayRe.ReplaceAllString(t, ""))
	case strings.HasPrefix(t, "map[string]"):
		return supported(t[len("map[string]"):])
	}
	return false
}

func modulePath(root string) string {
	f, err := os.Open(filepath.Join(root, "go.mod"))
	if err != nil {
		return ""
	}
	defer f.Close()
	s := bufio.NewScanner(f)
	for s.Scan() {
		if l := strings.TrimSpace(s.Text()); strings.HasPrefix(l, "module ") {
			return strings.Trim(strings.TrimSpace(l[7:]), "\"")
		}
	}
	return ""
}

func first(xs []string, n int) string {
	if len(xs) > n {
		xs = xs[:n]
	}
	return strings.Join(xs, ", ")
}

// What the files of one package (a folder and a package name) declare at the top level, between them:
// a function in one file calls the functions and writes the variables of the others.
type pkgKey struct{ dir, name string }

type pkgScope struct {
	funcs, vars map[string]bool
}

type parsedFile struct {
	path, pkg string
	src       []byte
	file      *ast.File
	scope     *pkgScope
}

func main() {
	root, out := os.Args[1], os.Args[2]
	mod := modulePath(root)
	fset := token.NewFileSet()
	fns := []Fn{}
	files := []parsedFile{}
	scopes := map[pkgKey]*pkgScope{}
	// first pass: read every file, so that the second sees the whole package
	filepath.WalkDir(root, func(p string, d fs.DirEntry, err error) error {
		if err != nil {
			return nil
		}
		if d.IsDir() {
			n := d.Name()
			if p != root && (strings.HasPrefix(n, ".") || n == "vendor" || n == "testdata" || n == "node_modules") {
				return filepath.SkipDir
			}
			return nil
		}
		if !strings.HasSuffix(p, ".go") || strings.HasSuffix(p, "_test.go") || strings.HasPrefix(d.Name(), "fast_anything") {
			return nil
		}
		src, err := os.ReadFile(p)
		if err != nil {
			return nil
		}
		f, err := parser.ParseFile(fset, p, src, parser.SkipObjectResolution)
		if err != nil {
			return nil
		}
		pkg := "main"
		if f.Name.Name != "main" {
			rel, _ := filepath.Rel(root, filepath.Dir(p))
			pkg = mod
			if rel != "." {
				pkg = mod + "/" + filepath.ToSlash(rel)
			}
		}
		key := pkgKey{filepath.Dir(p), f.Name.Name}
		scope := scopes[key]
		if scope == nil {
			scope = &pkgScope{funcs: map[string]bool{}, vars: map[string]bool{}}
			scopes[key] = scope
		}
		for _, decl := range f.Decls {
			switch d := decl.(type) {
			case *ast.FuncDecl:
				if d.Recv == nil {
					scope.funcs[d.Name.Name] = true
				}
			case *ast.GenDecl:
				if d.Tok == token.VAR {
					for _, s := range d.Specs {
						for _, n := range s.(*ast.ValueSpec).Names {
							if n.Name != "_" {
								scope.vars[n.Name] = true
							}
						}
					}
				}
			}
		}
		files = append(files, parsedFile{path: p, pkg: pkg, src: src, file: f, scope: scope})
		return nil
	})
	// second pass: describe each function against its whole package
	for _, pf := range files {
		for _, decl := range pf.file.Decls {
			fd, ok := decl.(*ast.FuncDecl)
			if !ok || fd.Body == nil {
				continue
			}
			fns = append(fns, describe(fset, pf.src, pf.path, pf.pkg, pf.file.Name.Name, fd, pf.scope.funcs, pf.scope.vars))
		}
	}
	data, _ := json.Marshal(fns)
	os.WriteFile(out, data, 0o644)
}

// The variable a store lands on: m[k] = v, g.f = v, *p = v, (x) = v and copy(buf[:n], s) all change x.
func rootIdent(e ast.Expr) *ast.Ident {
	for {
		switch x := e.(type) {
		case *ast.Ident:
			return x
		case *ast.IndexExpr:
			e = x.X
		case *ast.SelectorExpr:
			e = x.X
		case *ast.StarExpr:
			e = x.X
		case *ast.ParenExpr:
			e = x.X
		case *ast.SliceExpr:
			e = x.X
		default:
			return nil
		}
	}
}

func describe(fset *token.FileSet, src []byte, path, pkg, pkgName string, fd *ast.FuncDecl, funcs, vars map[string]bool) Fn {
	name := fd.Name.Name
	locals := map[string]bool{}
	fn := Fn{Package: pkg, PkgName: pkgName, Path: path, Name: name, Blockers: []string{}, Warnings: []string{}, Calls: []string{}, Params: []Param{}}
	fn.Symbol = pkg + "." + name
	if fd.Recv != nil && len(fd.Recv.List) > 0 {
		recv := types.ExprString(fd.Recv.List[0].Type)
		if strings.HasPrefix(recv, "*") {
			fn.Symbol = pkg + ".(" + recv + ")." + name
		} else {
			fn.Symbol = pkg + "." + recv + "." + name
		}
		fn.Blockers = append(fn.Blockers, "method (plain functions only for now)")
		for _, n := range fd.Recv.List[0].Names {
			locals[n.Name] = true
		}
	}
	if name == "main" || name == "init" {
		fn.Blockers = append(fn.Blockers, "the entry point")
	}
	if fd.Type.TypeParams != nil && len(fd.Type.TypeParams.List) > 0 {
		fn.Blockers = append(fn.Blockers, "generic function")
	}
	for _, field := range fd.Type.Params.List {
		t := types.ExprString(field.Type)
		// variadic: a slice inside the function, passed on with ... (the port takes a Vec)
		if !supported(strings.TrimPrefix(t, "...")) {
			fn.Blockers = append(fn.Blockers, "takes a "+t)
		}
		// a blank parameter can't be passed on by name: it counts as unnamed
		unnamed := len(field.Names) == 0
		for _, n := range field.Names {
			fn.Params = append(fn.Params, Param{Name: n.Name, Annotation: t})
			locals[n.Name] = true
			unnamed = unnamed || n.Name == "_"
		}
		if unnamed {
			fn.Blockers = append(fn.Blockers, "has unnamed parameters")
		}
	}
	// result types, one per result (named results are locals of the function too)
	var results []string
	if fd.Type.Results != nil {
		for _, field := range fd.Type.Results.List {
			t := types.ExprString(field.Type)
			if len(field.Names) == 0 {
				results = append(results, t)
			}
			for _, n := range field.Names {
				results = append(results, t)
				locals[n.Name] = true
			}
		}
	}
	switch {
	case len(results) == 0:
		fn.Blockers = append(fn.Blockers, "returns nothing")
	case len(results) == 1 || (len(results) == 2 && results[1] == "error"):
		// a value, or a value and an error: (T, error), which the port gives as Result<T, String>
		t := results[0]
		if len(results) == 2 {
			t = "(" + t + ", error)"
		}
		fn.Returns = &t
		if !supported(results[0]) {
			fn.Blockers = append(fn.Blockers, "returns a "+results[0])
		}
	default:
		fn.Blockers = append(fn.Blockers, "returns more than one value (other than a value and an error)")
	}
	io, nondet, helpers := []string{}, []string{}, []string{}
	seen := map[string]bool{}
	add := func(list *[]string, s string) {
		if !seen[s] {
			seen[s] = true
			*list = append(*list, s)
		}
	}
	writesGlobal, goroutines, channels := false, false, false
	// whether storing into e changes a package-level variable (not one that a local of the same name hides)
	writes := func(e ast.Expr) bool {
		id := rootIdent(e)
		return id != nil && vars[id.Name] && !locals[id.Name]
	}
	ast.Inspect(fd.Body, func(n ast.Node) bool {
		switch x := n.(type) {
		case *ast.GoStmt:
			goroutines = true
		case *ast.SendStmt, *ast.SelectStmt:
			channels = true
		case *ast.UnaryExpr:
			if x.Op == token.ARROW {
				channels = true
			}
		case *ast.AssignStmt:
			for _, l := range x.Lhs {
				if x.Tok == token.DEFINE {
					if id, ok := l.(*ast.Ident); ok {
						locals[id.Name] = true
					}
				} else if writes(l) {
					writesGlobal = true
				}
			}
		case *ast.RangeStmt:
			for _, e := range []ast.Expr{x.Key, x.Value} {
				if e == nil {
					continue
				}
				if id, ok := e.(*ast.Ident); ok && x.Tok == token.DEFINE {
					locals[id.Name] = true
				} else if x.Tok == token.ASSIGN && writes(e) {
					writesGlobal = true
				}
			}
		case *ast.FuncLit:
			// a closure's parameters and results hide package-level names too
			for _, list := range []*ast.FieldList{x.Type.Params, x.Type.Results} {
				if list != nil {
					for _, field := range list.List {
						for _, id := range field.Names {
							locals[id.Name] = true
						}
					}
				}
			}
		case *ast.ValueSpec:
			for _, id := range x.Names {
				locals[id.Name] = true
			}
		case *ast.IncDecStmt:
			if writes(x.X) {
				writesGlobal = true
			}
		case *ast.CallExpr:
			switch f := x.Fun.(type) {
			case *ast.SelectorExpr:
				if pk, ok := f.X.(*ast.Ident); ok {
					call := pk.Name + "." + f.Sel.Name
					s := f.Sel.Name
					if ioPkgs[pk.Name] || (pk.Name == "fmt" && (strings.HasPrefix(s, "Print") || strings.HasPrefix(s, "Fprint") || strings.Contains(s, "Scan"))) {
						add(&io, call)
					}
					if pk.Name == "rand" || (pk.Name == "time" && (s == "Now" || s == "Since" || s == "Until" || s == "Sleep")) {
						add(&nondet, call)
					}
				}
			case *ast.Ident:
				if f.Name == "println" || f.Name == "print" || f.Name == "panic" && false {
					add(&io, f.Name)
				}
				// the builtins that change what their first argument holds
				if (f.Name == "delete" || f.Name == "copy" || f.Name == "clear") && len(x.Args) > 0 && !funcs[f.Name] && !locals[f.Name] && writes(x.Args[0]) {
					writesGlobal = true
				}
				if funcs[f.Name] && f.Name != name {
					add(&helpers, f.Name)
				}
			}
		}
		return true
	})
	if len(io) > 0 {
		fn.Blockers = append(fn.Blockers, "does I/O: "+first(io, 3))
	}
	if len(nondet) > 0 {
		fn.Blockers = append(fn.Blockers, "not deterministic: "+first(nondet, 3))
	}
	if goroutines {
		fn.Blockers = append(fn.Blockers, "starts goroutines")
	}
	if channels {
		fn.Blockers = append(fn.Blockers, "uses channels")
	}
	if writesGlobal {
		fn.Blockers = append(fn.Blockers, "writes package-level variables")
	}
	if len(helpers) > 0 {
		fn.Calls = helpers
		fn.Warnings = append(fn.Warnings, "calls "+first(helpers, 3)+", they get ported together with it")
	}
	lbrace := fset.Position(fd.Body.Lbrace)
	rest := string(src[lbrace.Offset+1:])
	if i := strings.IndexByte(rest, '\n'); i >= 0 {
		rest = rest[:i]
	}
	if r := strings.TrimSpace(rest); r != "" && !strings.HasPrefix(r, "//") {
		fn.Blockers = append(fn.Blockers, "its { doesn't end a line (gofmt it)")
	}
	start, end := fset.Position(fd.Pos()), fset.Position(fd.End())
	fn.Line, fn.EndLine = start.Line, end.Line
	fn.Source = strings.ReplaceAll(string(src[start.Offset:end.Offset]), "\r", "")
	return fn
}
