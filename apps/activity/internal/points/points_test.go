package points

import "testing"

func TestAPhoneContactIsWorthLessThanACWOne(t *testing.T) {
	// The ordering is the point of the table, and it is the thing a future edit is most
	// likely to get wrong by accident.
	if For("20M", "CW") <= For("20M", "SSB") {
		t.Errorf("CW on 20M (%d) should be worth more than SSB (%d)",
			For("20M", "CW"), For("20M", "SSB"))
	}
	if For("20M", "SSB") <= For("20M", "FM") {
		t.Errorf("SSB on 20M (%d) should be worth more than FM (%d)",
			For("20M", "SSB"), For("20M", "FM"))
	}
}

func TestALowBandIsWorthMoreThanAHighOne(t *testing.T) {
	if For("80M", "SSB") <= For("2M", "SSB") {
		t.Errorf("80M SSB (%d) should be worth more than 2M SSB (%d)",
			For("80M", "SSB"), For("2M", "SSB"))
	}
}

func TestTheSameBandIsOneBandHoweverItIsTyped(t *testing.T) {
	// People type `70cm`, `70CM`, `70 cm` and `70-cm`. One band, one score.
	want := For("70cm", "CW")
	for _, spelling := range []string{"70CM", "70 cm", "70-cm", "70_cm", " 70CM "} {
		if got := For(spelling, "CW"); got != want {
			t.Errorf("For(%q) = %d, want %d", spelling, got, want)
		}
	}
}

func TestAnUnknownBandOrModeStillScores(t *testing.T) {
	// A contact that was made is a contact. Refusing to score it would leave a log with a
	// hole, and the operator would not know why.
	if got := For("33CM", "PSK31-HELL"); got <= 0 {
		t.Errorf("an unknown band and mode scored %d, want a positive number", got)
	}
	if got := For("", ""); got != Default {
		t.Errorf("For(\"\", \"\") = %d, want %d", got, Default)
	}
}

func TestTheScoredValuesAreTheTable(t *testing.T) {
	cases := []struct {
		band, mode string
		want       int
	}{
		{"20M", "CW", 6},   // 2 × 3
		{"20M", "SSB", 4},  // 2 × 2
		{"2M", "FM", 1},    // 1 × 1
		{"80M", "CW", 9},   // 3 × 3
		{"160M", "FT8", 6}, // 3 × 2
		{"70CM", "DV", 1},  // 1 × 1
	}
	for _, c := range cases {
		if got := For(c.band, c.mode); got != c.want {
			t.Errorf("For(%q, %q) = %d, want %d", c.band, c.mode, got, c.want)
		}
	}
}
