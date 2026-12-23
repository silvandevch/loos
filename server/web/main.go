// Command loos-web serves the LoOS website: the download page, the docs, and the release files that installed
// systems update from. It only reads. Releases are built and signed on the release laptop (server/release.py)
// and copied into the data directory; this server holds no key, so taking it over cannot forge an update.
package main

import (
	"bytes"
	"embed"
	"encoding/json"
	"flag"
	"fmt"
	"html/template"
	"io/fs"
	"log"
	"net/http"
	"net/url"
	"os"
	"path"
	"path/filepath"
	"strings"
	"time"

	"github.com/yuin/goldmark"
	"github.com/yuin/goldmark/ast"
	"github.com/yuin/goldmark/extension"
	"github.com/yuin/goldmark/parser"
	"github.com/yuin/goldmark/text"
	"github.com/yuin/goldmark/util"
)

//go:embed templates static
var assets embed.FS

var pageTemplate = template.Must(template.ParseFS(assets, "templates/*.html"))

const repoURL = "https://github.com/silvandevch/loos/blob/master/"

// The pages under /docs/, in menu order, by their path in the repository. Links to any other file go to GitHub.
var docs = []struct{ source, slug, name string }{
	{"README.md", "", "Overview"},
	{"docs/INSTALL.md", "install", "Install"},
	{"docs/UPDATES.md", "updates", "Updates"},
	{"docs/STATUS.md", "status", "Status"},
	{"docs/ARCHITECTURE.md", "architecture", "Architecture"},
	{"docs/BOOT.md", "boot", "Boot"},
	{"docs/MODULES.md", "modules", "Modules"},
	{"docs/BUILD.md", "build", "Build"},
	{"docs/DRIVERS.md", "drivers", "Drivers"},
	{"docs/NET.md", "net", "Network"},
	{"docs/SHELL.md", "shell", "Shell"},
	{"docs/shell-config.md", "shell-config", "Settings keys"},
	{"docs/PRISM.md", "prism", "Prism"},
}

type release struct {
	Version string `json:"version"`
	Notes   string `json:"notes"`
	ISO     string `json:"iso"`
	Bytes   int64  `json:"bytes"`
	SHA256  string `json:"sha256"`
	Date    string `json:"date"`
	// Empty for releases from before there was a recovery image.
	Recovery string `json:"recovery"`
}

func (r release) Size() string { return fmt.Sprintf("%.0f MB", float64(r.Bytes)/1e6) }

type menuItem struct {
	URL, Name string
	Current   bool
}

type page struct {
	Title   string
	Doc     template.HTML
	Menu    []menuItem
	Release *release
	Lines   template.HTML
}

// linkRewriter turns links between repository files into links between pages.
type linkRewriter struct{ from string }

func (l linkRewriter) Transform(doc *ast.Document, _ text.Reader, _ parser.Context) {
	_ = ast.Walk(doc, func(n ast.Node, entering bool) (ast.WalkStatus, error) {
		if link, ok := n.(*ast.Link); ok && entering {
			link.Destination = []byte(rewrite(l.from, string(link.Destination)))
		}
		return ast.WalkContinue, nil
	})
}

func rewrite(from, dest string) string {
	u, err := url.Parse(dest)
	if err != nil || u.IsAbs() || u.Host != "" || u.Path == "" {
		return dest
	}
	target := path.Join(path.Dir(from), u.Path)
	anchor := ""
	if u.Fragment != "" {
		anchor = "#" + u.Fragment
	}
	for _, d := range docs {
		if d.source == target {
			return "/docs/" + d.slug + anchor
		}
	}
	return repoURL + target + anchor
}

func render(source string, markdown []byte) (template.HTML, error) {
	md := goldmark.New(
		goldmark.WithExtensions(extension.GFM),
		goldmark.WithParserOptions(parser.WithAutoHeadingID(),
			parser.WithASTTransformers(util.Prioritized(linkRewriter{source}, 100))),
	)
	var out bytes.Buffer
	// Raw HTML in the Markdown is dropped (goldmark's default), so the output is safe to mark as HTML.
	err := md.Convert(markdown, &out)
	return template.HTML(out.String()), err
}

// files serves one directory of the data directory, without listings.
func files(prefix, dir string) http.Handler {
	server := http.StripPrefix(prefix, http.FileServer(http.Dir(dir)))
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if strings.HasSuffix(r.URL.Path, "/") {
			http.NotFound(w, r)
			return
		}
		if strings.HasSuffix(r.URL.Path, ".txt") || strings.HasSuffix(r.URL.Path, "SUMS") || strings.HasSuffix(r.URL.Path, ".sig") {
			w.Header().Set("Cache-Control", "no-store") // these change with every release
		}
		server.ServeHTTP(w, r)
	})
}

func write(w http.ResponseWriter, p page) {
	var out bytes.Buffer
	if err := pageTemplate.ExecuteTemplate(&out, "page.html", p); err != nil {
		log.Print(err)
		http.Error(w, "internal error", http.StatusInternalServerError)
		return
	}
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	_, _ = w.Write(out.Bytes())
}

// handler reads the data directory on every request, so an upload is live at once.
func handler(data string) http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /{$}", func(w http.ResponseWriter, _ *http.Request) {
		p := page{Title: "LoOS · Local only.", Lines: lines}
		var r release
		if raw, err := os.ReadFile(filepath.Join(data, "download", "release.json")); err == nil {
			if err := json.Unmarshal(raw, &r); err != nil {
				log.Print("release.json: ", err)
			} else {
				p.Release = &r
			}
		}
		write(w, p)
	})
	doc := func(w http.ResponseWriter, req *http.Request) {
		slug := req.PathValue("slug")
		for _, d := range docs {
			if d.slug != slug {
				continue
			}
			raw, err := os.ReadFile(filepath.Join(data, "src", filepath.FromSlash(d.source)))
			if err != nil {
				break
			}
			html, err := render(d.source, raw)
			if err != nil {
				log.Print(d.source, ": ", err)
				break
			}
			p := page{Title: d.name + " · LoOS", Doc: html}
			for _, m := range docs {
				p.Menu = append(p.Menu, menuItem{"/docs/" + m.slug, m.name, m.slug == slug})
			}
			write(w, p)
			return
		}
		http.NotFound(w, req)
	}
	mux.HandleFunc("GET /docs/{$}", doc)
	mux.HandleFunc("GET /docs/{slug}", doc)
	mux.Handle("GET /updates/", files("/updates/", filepath.Join(data, "updates")))
	mux.Handle("GET /download/", files("/download/", filepath.Join(data, "download")))
	static, err := fs.Sub(assets, "static")
	if err != nil {
		panic(err)
	}
	mux.Handle("GET /static/", http.StripPrefix("/static/", http.FileServerFS(static)))

	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("X-Content-Type-Options", "nosniff")
		w.Header().Set("Content-Security-Policy", "default-src 'self'; script-src 'none'; frame-ancestors 'none'")
		mux.ServeHTTP(w, r)
	})
}

func main() {
	addr := flag.String("addr", "127.0.0.1:18100", "address to listen on")
	data := flag.String("data", "/var/www/loos", "directory release.py uploads to")
	flag.Parse()
	server := &http.Server{
		Addr:              *addr,
		Handler:           handler(*data),
		ReadHeaderTimeout: 10 * time.Second,
		IdleTimeout:       time.Minute,
	}
	log.Printf("serving %s on %s", *data, *addr)
	log.Fatal(server.ListenAndServe())
}
