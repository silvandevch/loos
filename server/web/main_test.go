package main

import (
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestSite(t *testing.T) {
	data := t.TempDir()
	put := func(name, body string) {
		p := filepath.Join(data, name)
		if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(p, []byte(body), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	put("secret", "nope")
	put("updates/latest.txt", "loos-update 1\n")
	put("download/release.json", `{"version":"9.8.7","iso":"x.iso","bytes":5000000,"notes":"<script>","recovery":"r.iso"}`)
	put("src/README.md", "# Hi\n\n[i](docs/INSTALL.md#a) [s](src/x.c) <script>bad()</script>\n")

	get := func(url string) (int, string) {
		w := httptest.NewRecorder()
		handler(data).ServeHTTP(w, httptest.NewRequest(http.MethodGet, url, nil))
		return w.Code, w.Body.String()
	}
	expect := func(url string, code int, has ...string) {
		t.Helper()
		got, body := get(url)
		if got != code {
			t.Errorf("%s: status %d, want %d", url, got, code)
		}
		for _, h := range has {
			if !strings.Contains(body, h) {
				t.Errorf("%s: missing %q in %s", url, h, body)
			}
		}
		if strings.Contains(body, "<script>") || strings.Contains(body, "nope") {
			t.Errorf("%s: leaked: %s", url, body)
		}
	}
	expect("/", 200, "Download LoOS 9.8.7", "Download the ISO, 5 MB", `href="/download/r.iso"`, "&lt;script&gt;", `<svg class="waves"`)
	expect("/docs/", 200, `href="/docs/install#a"`, `href="`+repoURL+`src/x.c"`, `id="hi"`)
	expect("/docs/install", 404) // listed, but not uploaded
	expect("/docs/secret", 404)
	expect("/updates/latest.txt", 200, "loos-update 1")
	expect("/updates/", 404)
	expect("/static/style.css", 200)
	if code, body := get("/updates/..%2fsecret"); code == 200 || strings.Contains(body, "nope") {
		t.Errorf("traversal: %d %s", code, body)
	}
}
