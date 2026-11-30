// Package awards defines what an award requires, evaluates it, and issues it.
//
// ## The rule vocabulary is closed
//
// A definition's `rules` is a small JSON tree over a fixed set of node types. The alternative —
// free-form JSON — is what core's programme policy had before A11: a rule nobody validates is
// a comment, and a typo is invisible. So a definition is **refused at write time** if it names
// a node this file does not implement, and the same tree is what the evaluator walks.
//
// ## Progress is materialised, not computed on read
//
// A GET that runs a rule engine is a page load that becomes a transaction. Evaluation happens
// in the worker when an activation closes, and on demand before a request; the read endpoint
// serves the stored row with the time it was built.
//
// ## Idempotent per (award, account)
//
// `award_progress` is keyed on the pair, and every write is an upsert, so re-running evaluation
// cannot duplicate a row — the acceptance criterion, and also the property that makes the job
// safe to retry.

package awards

import (
	"encoding/json"
	"errors"
	"fmt"
	"sort"
	"strings"
)

// Node types the evaluator understands. Anything else is refused.
const (
	TypeAtLeast = "at_least"
	TypeAll     = "all"
	TypeAny     = "any"
)

// Metrics a leaf can count.
const (
	MetricClosedActivations = "closed_activations"
	MetricQsoCount          = "qso_count"
	MetricDistinctEntities  = "distinct_entities"
	MetricDistinctCallsigns = "distinct_callsigns"
	MetricDistinctBands     = "distinct_bands"
	MetricDistinctModes     = "distinct_modes"
	MetricTotalPoints       = "total_points"
)

// Metrics is every metric name, for the error message a bad definition gets.
var Metrics = []string{
	MetricClosedActivations, MetricQsoCount, MetricDistinctEntities, MetricDistinctCallsigns,
	MetricDistinctBands, MetricDistinctModes, MetricTotalPoints,
}

// Facts is the participant's log, as the evaluator needs it.
type Facts struct {
	ClosedActivations int `json:"closedActivations"`
	QsoCount          int `json:"qsoCount"`
	DistinctEntities  int `json:"distinctEntities"`
	DistinctCallsigns int `json:"distinctCallsigns"`
	DistinctBands     int `json:"distinctBands"`
	DistinctModes     int `json:"distinctModes"`
	TotalPoints       int `json:"totalPoints"`
}

// Value returns the metric the tree names, or `ErrUnknownMetric`.
func (f Facts) Value(metric string) (int, error) {
	switch metric {
	case MetricClosedActivations:
		return f.ClosedActivations, nil
	case MetricQsoCount:
		return f.QsoCount, nil
	case MetricDistinctEntities:
		return f.DistinctEntities, nil
	case MetricDistinctCallsigns:
		return f.DistinctCallsigns, nil
	case MetricDistinctBands:
		return f.DistinctBands, nil
	case MetricDistinctModes:
		return f.DistinctModes, nil
	case MetricTotalPoints:
		return f.TotalPoints, nil
	default:
		return 0, fmt.Errorf("%w: %q", ErrUnknownMetric, metric)
	}
}

// ErrUnknownMetric means a definition names a metric this build does not count.
var ErrUnknownMetric = errors.New("awards: unknown metric")

// ErrInvalidRules means a definition cannot be evaluated as written.
var ErrInvalidRules = errors.New("awards: invalid rules")

// Requirement is one leaf of the tree, as an evaluator saw it.
type Requirement struct {
	Rule  string `json:"rule"`
	Have  int    `json:"have"`
	Need  int    `json:"need"`
	Met   bool   `json:"met"`
	Label string `json:"label"`
}

// Result is what evaluation produced.
type Result struct {
	Satisfied    bool          `json:"satisfied"`
	Requirements []Requirement `json:"requirements"`
}

// node is the parsed tree. One shape for all three types keeps the evaluator a single switch.
// node is the parsed tree. `of` is a single node for `at_least` and a list for `all`/`any`,
// because that is the shape the contract's example uses:
//
//	{"type": "at_least", "count": 25, "of": {"type": "distinct_entities"}}
//	{"type": "all", "of": [ {...}, {...} ]}
//
// One field, decoded by attempting both forms: a JSON document cannot tell a one-element array
// from a node until it is read.
type node struct {
	Type     string
	Count    int
	Metric   string
	Children []node
}

// UnmarshalJSON reads the two shapes the contract allows.
func (n *node) UnmarshalJSON(data []byte) error {
	var raw struct {
		Type  string          `json:"type"`
		Count int             `json:"count"`
		Of    json.RawMessage `json:"of"`
	}
	decoder := json.NewDecoder(strings.NewReader(string(data)))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&raw); err != nil {
		return err
	}
	n.Type = raw.Type
	n.Count = raw.Count

	if len(raw.Of) == 0 {
		return nil
	}
	// A list of children, or one child?
	if trimmed := strings.TrimSpace(string(raw.Of)); strings.HasPrefix(trimmed, "[") {
		var children []node
		if err := json.Unmarshal(raw.Of, &children); err != nil {
			return err
		}
		n.Children = children
		return nil
	}
	var child node
	if err := json.Unmarshal(raw.Of, &child); err != nil {
		return err
	}
	// `at_least` names its metric with a leaf here; `all`/`any` may hold a single child too.
	if child.Type != "" && n.Type == TypeAtLeast {
		n.Metric = child.Type
		return nil
	}
	n.Children = []node{child}
	return nil
}

// Validate refuses a definition that cannot be evaluated.
//
// Called where a definition is written: an invalid tree stored in the database is a
// definition that fails when somebody's log is being evaluated, which is the worst moment to
// find out.
func Validate(raw json.RawMessage) error {
	_, err := parse(raw)
	return err
}

func parse(raw json.RawMessage) (node, error) {
	if len(raw) == 0 {
		return node{}, fmt.Errorf("%w: a definition needs rules", ErrInvalidRules)
	}
	var parsed node
	decoder := json.NewDecoder(strings.NewReader(string(raw)))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&parsed); err != nil {
		return node{}, fmt.Errorf("%w: %v", ErrInvalidRules, err)
	}
	if err := validate(parsed); err != nil {
		return node{}, err
	}
	return parsed, nil
}

// validate checks an already-parsed tree.
//
// A separate function rather than re-marshalling each child: a node that has been decoded
// carries Go field names, and decoding it again would fail on the very fields the decoder
// just filled.
func validate(current node) error {
	switch current.Type {
	case TypeAtLeast:
		if current.Count <= 0 {
			return fmt.Errorf("%w: at_least needs a positive count", ErrInvalidRules)
		}
		if current.Metric == "" {
			return fmt.Errorf("%w: at_least needs a metric; one of %s",
				ErrInvalidRules, strings.Join(Metrics, ", "))
		}
		known := false
		for _, metric := range Metrics {
			if current.Metric == metric {
				known = true
			}
		}
		if !known {
			return fmt.Errorf("%w: %q is not a metric this platform counts (one of %s)",
				ErrInvalidRules, current.Metric, strings.Join(Metrics, ", "))
		}
		if len(current.Children) > 0 {
			return fmt.Errorf("%w: at_least has no children", ErrInvalidRules)
		}
	case TypeAll, TypeAny:
		if len(current.Children) == 0 {
			return fmt.Errorf("%w: %s needs at least one child", ErrInvalidRules, current.Type)
		}
		if current.Count != 0 || current.Metric != "" {
			return fmt.Errorf("%w: %s takes only children", ErrInvalidRules, current.Type)
		}
		for _, child := range current.Children {
			if err := validate(child); err != nil {
				return err
			}
		}
	default:
		return fmt.Errorf("%w: %q is not a rule type; use %s, %s or %s",
			ErrInvalidRules, current.Type, TypeAtLeast, TypeAll, TypeAny)
	}
	return nil
}

// Evaluate walks the tree and reports every leaf, so a screen can say what is missing rather
// than only that something is.
func Evaluate(raw json.RawMessage, facts Facts) (Result, error) {
	parsed, err := parse(raw)
	if err != nil {
		return Result{}, err
	}
	requirements := make([]Requirement, 0, 4)
	satisfied := walk(parsed, facts, &requirements)
	sort.SliceStable(requirements, func(left, right int) bool {
		// Unmet first: the thing a participant needs to know comes first.
		if requirements[left].Met != requirements[right].Met {
			return !requirements[left].Met
		}
		return requirements[left].Rule < requirements[right].Rule
	})
	return Result{Satisfied: satisfied, Requirements: requirements}, nil
}

// walk evaluates one node, collecting its leaves.
func walk(current node, facts Facts, requirements *[]Requirement) bool {
	switch current.Type {
	case TypeAll:
		met := true
		for _, child := range current.Children {
			// Not short-circuited: a participant needs to see every unmet condition, not
			// the first one.
			if !walk(child, facts, requirements) {
				met = false
			}
		}
		return met
	case TypeAny:
		met := false
		for _, child := range current.Children {
			if walk(child, facts, requirements) {
				met = true
			}
		}
		return met
	case TypeAtLeast:
		have, err := facts.Value(current.Metric)
		if err != nil {
			return false
		}
		*requirements = append(*requirements, Requirement{
			Rule:  current.Metric,
			Have:  have,
			Need:  current.Count,
			Met:   have >= current.Count,
			Label: labelFor(current.Metric, current.Count),
		})
		return have >= current.Count
	default:
		return false
	}
}

// labelFor is the sentence the screen shows. Written here rather than in the client so a new
// metric cannot arrive without one.
func labelFor(metric string, count int) string {
	switch metric {
	case MetricClosedActivations:
		return fmt.Sprintf("%d closed activation", count)
	case MetricQsoCount:
		return fmt.Sprintf("%d contacts logged", count)
	case MetricDistinctEntities:
		return fmt.Sprintf("%d different places", count)
	case MetricDistinctCallsigns:
		return fmt.Sprintf("%d different callsigns worked", count)
	case MetricDistinctBands:
		return fmt.Sprintf("%d different bands", count)
	case MetricDistinctModes:
		return fmt.Sprintf("%d different modes", count)
	case MetricTotalPoints:
		return fmt.Sprintf("%d points", count)
	default:
		return metric
	}
}
