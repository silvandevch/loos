package main

import (
	"fmt"
	"html/template"
	"math"
	"strings"
)

// The "Lines" wallpaper of the LoOS desktop (crates/loos-shell/src/wallart.rs), drawn here as SVG: a bundle of thin
// lines twisting between two edges, on a 1104 x 709 sheet.
var (
	edgeA = [][2]float64{{-40, 495}, {268, 190}, {478, 502}, {697, 222}, {975, 527}, {1190, 330}, {1400, 480}}
	edgeB = [][2]float64{{-260, 420}, {30, 251}, {360, 456}, {562, 375}, {782, 511}, {1060, 285}, {1270, 470}, {1500, 260}}
)

// edge is the height of an edge at x, eased between its turning points.
func edge(points [][2]float64, x float64) float64 {
	i := 0
	for i < len(points)-2 && x >= points[i+1][0] {
		i++
	}
	p, q := points[i], points[i+1]
	t := min(max((x-p[0])/(q[0]-p[0]), 0), 1)
	return p[1] + (q[1]-p[1])*(1-math.Cos(math.Pi*t))/2
}

func drawLines() template.HTML {
	const count = 27
	var b strings.Builder
	b.WriteString(`<svg class="waves" viewBox="0 0 1104 709" preserveAspectRatio="xMidYMid slice" aria-hidden="true" focusable="false">` +
		`<defs><linearGradient id="hue" x1="0" x2="1104" gradientUnits="userSpaceOnUse">` +
		`<stop offset="0" stop-color="#f5c2e7"/><stop offset=".5" stop-color="#b4befe"/><stop offset="1" stop-color="#89dceb"/>` +
		`</linearGradient></defs><g fill="none" stroke="url(#hue)" stroke-width="1">`)
	for l := range count {
		u := float64(l) / (count - 1)
		b.WriteString(`<path d="`)
		for x := 0; x <= 1104; x += 8 {
			fx := float64(x)
			a, other := edge(edgeA, fx), edge(edgeB, fx)
			// The middle lines hang a little, so the knots are woven rather than single points.
			y := a + (other-a)*u + u*(1-u)*14*math.Sin(fx*5*math.Pi/1800)
			op := 'L'
			if x == 0 {
				op = 'M'
			}
			fmt.Fprintf(&b, "%c%d %.1f", op, x, y)
		}
		b.WriteString(`"/>`)
	}
	b.WriteString(`</g></svg>`)
	return template.HTML(b.String())
}

var lines = drawLines()
