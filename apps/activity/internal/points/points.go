// Package points turns a band and a mode into the points a contact is worth.
//
// ## Why this is a table and not a rule engine
//
// A programme's rules are composed in `core` (ADR-0014) and published as a versioned policy.
// Evaluating them here would need `activity` to fetch that policy and interpret it, which is
// P6's job — awards are where a policy is actually applied.
//
// Until then this is the baseline every programme in this space starts from, stated once,
// in code, with the numbers visible: a contact is worth more per mode the harder the mode is
// to make, and a low band is worth more than a high one for the same mode. When P6 evaluates
// a published policy, this table becomes its default and the function signature does not
// change.
package points

import "strings"

// modeWeight is the multiplier a mode contributes.
//
// The order is the conventional one in the programmes this platform is modelled on: CW is
// worth three, a phone contact one. Digits count as phone, which is where they are used on
// the bands this platform serves.
var modeWeight = map[string]int{
	"CW":    3,
	"SSB":   2,
	"PHONE": 2,
	"AM":    2,
	"FM":    1,
	"DATA":  2,
	"FT8":   2,
	"FT4":   2,
	"RTTY":  2,
	"PSK":   2,
	"DIGI":  2,
	"JS8":   2,
	"DV":    1,
	"C4FM":  1,
	"DMR":   1,
	"DSTAR": 1,
}

// bandWeight is the multiplier a band contributes.
//
// Low bands carry further per watt and are harder to work from a summit with a handheld, so
// they score higher. This is a coarse split — not a per-programme one — and deliberately so:
// a table with sixteen rows that anybody can read beats a rules engine nobody can.
var bandWeight = map[string]int{
	"160M": 3, "80M": 3, "40M": 2,
	"30M": 2, "20M": 2, "17M": 1, "15M": 1,
	"12M": 1, "10M": 1, "6M": 1,
	"2M": 1, "70CM": 1, "23CM": 1,
}

// Default is what an unknown band or mode is worth. One, not zero: a contact that was made is
// a contact, and a zero would silently make a log contribute nothing to anything.
const Default = 1

// For returns the points one contact is worth.
//
// Band and mode are matched without case and ignoring the separators people type, so `70cm`,
// `70CM` and `70 cm` are one band. An unknown value scores `Default` rather than failing: the
// contact happened, and refusing to score it would leave a log with a hole in it.
func For(band, mode string) int {
	bandFactor, known := bandWeight[normalise(band)]
	if !known {
		bandFactor = Default
	}
	modeFactor, known := modeWeight[normalise(mode)]
	if !known {
		modeFactor = Default
	}
	return bandFactor * modeFactor
}

// normalise strips spaces, hyphens and slashes and upper-cases what is left.
func normalise(value string) string {
	replacer := strings.NewReplacer(" ", "", "-", "", "/", "", "_", "")
	return strings.ToUpper(replacer.Replace(strings.TrimSpace(value)))
}

// BandOf maps a frequency in metres to the band label the platform uses. It exists for the
// ADIF import, which carries frequencies; the live logging screen sends the band directly.
func BandOf(metres string) string {
	return strings.ToUpper(strings.TrimSpace(metres))
}
