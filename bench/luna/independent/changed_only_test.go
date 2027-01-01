package rego

import "testing"

func TestChangedOnly(t *testing.T) {
	d := &ProfileDiff{Changed: map[string]*RuleStatDelta{"data.example.allow": {EvalsDelta: 1}}}
	if !d.HasChanges() {
		t.Fatal("HasChanges returned false with Changed populated and Added and Removed nil")
	}
}
