package main

import (
	"errors"
	"testing"
)

// The scaffold's one behaviour — a status line — is gone; what replaces it is a real service.
// What is still worth pinning is that `--version` answers without reading configuration, so a
// container can be asked what it is without being given what it needs to run.
func TestVersionIsAnsweredWithoutConfiguration(t *testing.T) {
	for _, flag := range []string{"--version", "version"} {
		t.Run(flag, func(t *testing.T) {
			if err := runWith([]string{flag}); !errors.Is(err, errVersion) {
				t.Fatalf("runWith(%q) = %v, want errVersion", flag, err)
			}
		})
	}
}
