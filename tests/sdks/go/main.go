// Sends what the test asks for on standard input.
package main

import (
	"bufio"
	"context"
	"fmt"
	"math"
	"os"
	"strconv"
	"time"

	"github.com/getsentry/sentry-go"
)

func main() {
	mode := os.Getenv("MODE")
	if mode == "snippet" {
		snippet(steps)
		return
	}
	options := sentry.ClientOptions{
		Dsn:         os.Getenv("DSN"),
		Release:     "shop@1.4.2",
		Environment: "staging",
	}
	if mode == "everything" {
		options.EnableTracing = true
		options.TracesSampleRate = 1.0
		options.AttachStacktrace = true
	}
	if err := sentry.Init(options); err != nil {
		panic(err)
	}
	steps()
}

func steps() {
	describeMachine()
	fmt.Println("ready")
	input := bufio.NewScanner(os.Stdin)
	for input.Scan() {
		switch step := input.Text(); step {
		case "event":
			event()
		case "logs":
			logs()
		case "check_ins":
			checkIns()
		case "stopped":
			stopped()
		default:
			panic(step)
		}
		if !sentry.Flush(10 * time.Second) {
			panic("not everything was sent")
		}
		fmt.Println("done")
	}
}

type PriceError struct {
	Order int
	Cause error
}

func (err PriceError) Error() string {
	return fmt.Sprintf("order %d has no price", err.Order)
}

func (err PriceError) Unwrap() error {
	return err.Cause
}

func findPrice(order int) (int, error) {
	price, err := strconv.Atoi("")
	if err != nil {
		return 0, PriceError{order, err}
	}
	return price, nil
}

var order = 17

func event() {
	sentry.ConfigureScope(func(scope *sentry.Scope) {
		scope.SetUser(sentry.User{ID: "42", Email: "ada@example.com"})
		scope.SetTag("plan", "pro")
	})
	sentry.AddBreadcrumb(&sentry.Breadcrumb{Category: "cart", Message: "Opened the cart"})
	if _, err := findPrice(order); err != nil {
		sentry.CaptureException(err)
	}
	order++
}

func logs() {
	logger := sentry.NewLogger(context.Background())
	logger.Trace().Emit("Looking for the price")
	logger.Debug().Emit("The cache is cold")
	logger.Info().Emitf("Order %d took %v s", 17, 0.25)
	logger.Warn().
		String("shop.name", "Zoë’s ☕").
		Bool("shop.open", true).
		Int("shop.orders", 3).
		Int64("shop.largest", math.MaxInt64).
		Float64("shop.rate", 0.5).
		StringSlice("shop.tags", []string{"new", "sale"}).
		Emit("The price is old")
	logger.Error().Emit("The price is missing")
	// Fatal() would also end the application.
	logger.LFatal().Emit("The shop is closed")
}

func checkIns() {
	config := &sentry.MonitorConfig{
		Schedule:      sentry.CrontabSchedule("*/5 * * * *"),
		CheckInMargin: 2,
		MaxRuntime:    10,
		Timezone:      "Europe/London",
	}
	run := sentry.CaptureCheckIn(&sentry.CheckIn{
		MonitorSlug: "send-invoices",
		Status:      sentry.CheckInStatusInProgress,
	}, config)
	sentry.CaptureCheckIn(&sentry.CheckIn{
		ID:          *run,
		MonitorSlug: "send-invoices",
		Status:      sentry.CheckInStatusOK,
		Duration:    1500 * time.Millisecond,
	}, config)
}

// One of each that Warder does not store, and an Event with an attachment.
func stopped() {
	transaction := sentry.StartSpan(context.Background(), "http.server", sentry.WithTransactionName("GET /cart"))
	time.Sleep(10 * time.Millisecond)
	sentry.NewMeter(transaction.Context()).Count("orders", 1)
	transaction.Finish()
	sentry.WithScope(func(scope *sentry.Scope) {
		scope.AddAttachment(&sentry.Attachment{Filename: "cart.csv", Payload: []byte("total,0\n")})
		event()
	})
}
