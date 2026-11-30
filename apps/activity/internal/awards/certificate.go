package awards

import (
	"bytes"
	"encoding/xml"
	"fmt"
	"time"
)

// Certificate is what gets written to the records bucket.
//
// SVG rather than PDF. A PDF needs a font embedded, a generator library, and a binary nobody
// can diff; an SVG is text, prints from a browser, scales to any paper, and can be read in a
// code review. The certificate is a record of an achievement, not a document format.
type Certificate struct {
	// AwardName is what the award is called, as the administrator wrote it.
	AwardName string
	// AwardCode is the stable code, printed small.
	AwardCode string
	// Recipient is the callsign.
	Recipient string
	// IssuedAt is when it was earned.
	IssuedAt time.Time
	// Certificate is the issuance id, printed so a printed copy can be traced back.
	Certificate string
}

// SVG renders the certificate.
//
// Every value is escaped: a certificate carries text an administrator typed and a name a
// participant typed, and an SVG is XML that a browser will parse. An unescaped `&` in an award
// name is a broken document; an unescaped `<` is an injection.
func (c Certificate) SVG() ([]byte, error) {
	var out bytes.Buffer
	out.WriteString(`<?xml version="1.0" encoding="UTF-8"?>` + "\n")
	out.WriteString(`<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 842 595" width="842" height="595" role="img">` + "\n")
	if err := writeElement(&out, "title", fmt.Sprintf("%s — %s", c.AwardName, c.Recipient)); err != nil {
		return nil, err
	}
	out.WriteString(`<rect width="842" height="595" fill="#f7f2e9"/>` + "\n")
	out.WriteString(`<rect x="28" y="28" width="786" height="539" rx="24" fill="#fffdf9" stroke="#e6dbca" stroke-width="2"/>` + "\n")
	out.WriteString(`<rect x="28" y="28" width="786" height="10" rx="5" fill="#c05f3c"/>` + "\n")

	lines := []struct {
		y      int
		size   int
		weight int
		fill   string
		text   string
	}{
		{120, 20, 600, "#9a8b76", "M Y O T A"},
		{190, 44, 700, "#342a20", c.AwardName},
		{240, 20, 400, "#6b5d4c", "awarded to"},
		{320, 56, 700, "#a84a2a", c.Recipient},
		{390, 18, 400, "#6b5d4c", "for the activations and contacts recorded on this platform"},
		{470, 16, 400, "#9a8b76", fmt.Sprintf("Issued %s · award %s", c.IssuedAt.Format("2 January 2006"), c.AwardCode)},
		{500, 12, 400, "#9a8b76", fmt.Sprintf("Certificate %s", c.Certificate)},
	}
	for _, line := range lines {
		out.WriteString(fmt.Sprintf(
			`<text x="421" y="%d" text-anchor="middle" font-family="ui-rounded, Segoe UI, Helvetica, sans-serif" font-size="%d" font-weight="%d" fill="%s">`,
			line.y, line.size, line.weight, line.fill))
		if err := escapeText(&out, line.text); err != nil {
			return nil, err
		}
		out.WriteString("</text>\n")
	}
	out.WriteString("</svg>\n")
	return out.Bytes(), nil
}

// writeElement writes `<name>escaped text</name>`.
func writeElement(out *bytes.Buffer, name, text string) error {
	out.WriteString("<" + name + ">")
	if err := escapeText(out, text); err != nil {
		return err
	}
	out.WriteString("</" + name + ">")
	return nil
}

// escapeText writes `value` with XML escaping, and refuses a byte XML cannot carry.
func escapeText(out *bytes.Buffer, value string) error {
	return xml.EscapeText(out, []byte(value))
}
