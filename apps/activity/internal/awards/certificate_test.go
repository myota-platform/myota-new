package awards

import (
	"strings"
	"testing"
	"time"
)

func TestTheCertificateIsWellFormedXML(t *testing.T) {
	certificate := Certificate{
		AwardName:   "Explorer 50",
		AwardCode:   "explorer-50",
		Recipient:   "EA7KLK",
		IssuedAt:    time.Date(2026, 11, 30, 12, 0, 0, 0, time.UTC),
		Certificate: "8a1d4f62-5b9c-4e37-9d08-2c6e1b7a4f95",
	}
	body, err := certificate.SVG()
	if err != nil {
		t.Fatalf("SVG: %v", err)
	}
	document := string(body)
	if !strings.HasPrefix(document, "<?xml") {
		t.Error("the document does not declare itself XML")
	}
	if !strings.Contains(document, "Explorer 50") || !strings.Contains(document, "EA7KLK") {
		t.Error("the certificate does not name the award and the recipient")
	}
	if !strings.Contains(document, "30 November 2026") {
		t.Error("the certificate does not carry the issue date")
	}
}

func TestAnAmpersandInANameDoesNotBreakTheDocument(t *testing.T) {
	// Both strings are typed by people: an award name by an administrator, a callsign by a
	// participant. An SVG is XML a browser parses, so an unescaped `&` is a broken document
	// and an unescaped `<` is an injection.
	certificate := Certificate{
		AwardName: "Summits & Coasts <test>",
		Recipient: "EA7KLK",
		IssuedAt:  time.Now(),
	}
	body, err := certificate.SVG()
	if err != nil {
		t.Fatalf("SVG: %v", err)
	}
	document := string(body)
	if strings.Contains(document, "Summits & Coasts <test>") {
		t.Error("the award name was written into the document unescaped")
	}
	if !strings.Contains(document, "Summits &amp; Coasts &lt;test&gt;") {
		t.Errorf("the name was not escaped as XML: %s", document)
	}
}
