package main

import (
	"runtime"

	"github.com/getsentry/sentry-go"
)

// The SDK describes the computer in what it sends. Captures are public, so it sees a made-up one with
// two processors: it keeps what is set already, and reads how many the runtime uses.
func describeMachine() {
	runtime.GOMAXPROCS(2)
	sentry.ConfigureScope(func(scope *sentry.Scope) {
		scope.SetContext("device", sentry.Context{"num_cpu": 2})
	})
}
