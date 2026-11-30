package awards

import (
	"encoding/json"
	"strings"
	"testing"
)

func rules(document string) json.RawMessage {
	return json.RawMessage(document)
}

func TestTheContractsExampleValidates(t *testing.T) {
	// The exact tree the contract's `/v1/admin/awards` example carries. If this ever stops
	// validating, the contract and the evaluator have parted company.
	document := `{"type":"at_least","count":25,"of":{"type":"distinct_entities"}}`
	if err := Validate(rules(document)); err != nil {
		t.Fatalf("Validate: %v", err)
	}

	result, err := Evaluate(rules(document), Facts{DistinctEntities: 30})
	if err != nil {
		t.Fatalf("Evaluate: %v", err)
	}
	if !result.Satisfied {
		t.Errorf("30 distinct entities did not satisfy “at least 25”: %+v", result)
	}
	if len(result.Requirements) != 1 || result.Requirements[0].Have != 30 || result.Requirements[0].Need != 25 {
		t.Errorf("requirements = %+v", result.Requirements)
	}
}

func TestANestedAllReportsEveryUnmetLeaf(t *testing.T) {
	document := `{"type":"all","of":[
		{"type":"at_least","count":10,"of":{"type":"closed_activations"}},
		{"type":"at_least","count":100,"of":{"type":"qso_count"}},
		{"type":"at_least","count":3,"of":{"type":"distinct_bands"}}
	]}`
	result, err := Evaluate(rules(document), Facts{ClosedActivations: 12, QsoCount: 40, DistinctBands: 3})
	if err != nil {
		t.Fatalf("Evaluate: %v", err)
	}
	if result.Satisfied {
		t.Fatal("a log short of the contact count satisfied the award")
	}
	// Every leaf is reported, and the unmet ones come first: a participant needs to see what
	// is missing, not just the first thing that failed.
	if len(result.Requirements) != 3 {
		t.Fatalf("requirements = %+v", result.Requirements)
	}
	if result.Requirements[0].Rule != MetricQsoCount || result.Requirements[0].Met {
		t.Errorf("the first requirement should be the unmet contacts one: %+v", result.Requirements[0])
	}
}

func TestAnyNeedsOneChild(t *testing.T) {
	document := `{"type":"any","of":[
		{"type":"at_least","count":50,"of":{"type":"qso_count"}},
		{"type":"at_least","count":1,"of":{"type":"total_points"}}
	]}`
	result, err := Evaluate(rules(document), Facts{QsoCount: 2, TotalPoints: 4})
	if err != nil {
		t.Fatalf("Evaluate: %v", err)
	}
	if !result.Satisfied {
		t.Errorf("one satisfied branch did not satisfy any: %+v", result)
	}
}

func TestAMisspelledMetricIsRefusedAtWriteTime(t *testing.T) {
	// The property that makes the vocabulary worth having: a typo is a refusal, not an award
	// that quietly never triggers.
	for _, document := range []string{
		`{"type":"at_least","count":5,"of":{"type":"distinct_entenities"}}`,
		`{"type":"at_least","count":5,"of":{"type":"qso_count","extra":1}}`,
		`{"type":"at_least","count":0,"of":{"type":"qso_count"}}`,
		`{"type":"at_least","of":{"type":"qso_count"}}`,
		`{"type":"all","of":[]}`,
		`{"type":"most","count":5,"of":{"type":"qso_count"}}`,
		`{}`,
		`not json`,
	} {
		if err := Validate(rules(document)); err == nil {
			t.Errorf("%s validated; it should have been refused", document)
		}
	}
}

func TestAParticipantStartingFromNothingSeesEveryRequirementUnmet(t *testing.T) {
	document := `{"type":"all","of":[
		{"type":"at_least","count":1,"of":{"type":"closed_activations"}},
		{"type":"at_least","count":1,"of":{"type":"qso_count"}}
	]}`
	result, err := Evaluate(rules(document), Facts{})
	if err != nil {
		t.Fatalf("Evaluate: %v", err)
	}
	if result.Satisfied {
		t.Fatal("an empty log satisfied an award")
	}
	for _, requirement := range result.Requirements {
		if requirement.Met || requirement.Have != 0 {
			t.Errorf("requirement %+v should be unmet with nothing logged", requirement)
		}
		if !strings.Contains(requirement.Label, "1") {
			t.Errorf("the label does not say what is needed: %q", requirement.Label)
		}
	}
}

func TestAValueNamingAnUnknownMetricIsAnError(t *testing.T) {
	if _, err := (Facts{}).Value("nonsense"); err == nil {
		t.Fatal("Value accepted a metric that does not exist")
	}
}
