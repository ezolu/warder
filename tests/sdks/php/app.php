<?php

// Sends what the test asks for on standard input.

use Sentry\Attachment\Attachment;
use Sentry\CheckInStatus;
use Sentry\MonitorConfig;
use Sentry\MonitorSchedule;
use Sentry\SentrySdk;
use Sentry\State\Scope;
use Sentry\Tracing\TransactionContext;

require __DIR__ . '/vendor/autoload.php';

function start(): void
{
    $mode = getenv('MODE');
    if ($mode === 'snippet') {
        eval(getenv('SNIPPET'));

        return;
    }
    $options = [];
    if ($mode === 'everything') {
        $options = [
            'traces_sample_rate' => 1.0,
            'profiles_sample_rate' => 1.0,
            'send_client_reports' => true,
        ];
    }
    \Sentry\init([
        'dsn' => getenv('DSN'),
        'release' => 'shop@1.4.2',
        'environment' => 'staging',
        'enable_logs' => true,
    ] + $options);
}

function find_price(int $order): int
{
    $prices = [];
    try {
        return $prices[$order] ?? throw new OutOfBoundsException("no order {$order}");
    } catch (OutOfBoundsException $error) {
        throw new RuntimeException("order {$order} has no price", 0, $error);
    }
}

function event(): void
{
    static $order = 17;
    \Sentry\configureScope(function (Scope $scope): void {
        $scope->setUser(['id' => '42', 'email' => 'ada@example.com']);
        $scope->setTag('plan', 'pro');
    });
    \Sentry\addBreadcrumb('cart', 'Opened the cart');
    try {
        find_price($order++);
    } catch (RuntimeException $error) {
        \Sentry\captureException($error);
    }
}

function logs(): void
{
    $logger = \Sentry\logger();
    $logger->trace('Looking for the price');
    $logger->debug('The cache is cold');
    $logger->info('Order %d took %s s', [17, 0.25]);
    $logger->warn('The price is old', attributes: [
        'shop.name' => 'Zoë’s ☕',
        'shop.open' => true,
        'shop.orders' => 3,
        'shop.largest' => PHP_INT_MAX,
        'shop.rate' => 0.5,
        'shop.tags' => ['new', 'sale'],
    ]);
    $logger->error('The price is missing');
    $logger->fatal('The shop is closed');
}

/** The SDK keeps the Logs of a request until its end, up to this many. */
function many_logs(): void
{
    for ($order = 1; $order <= 1000; $order++) {
        \Sentry\logger()->info('Packed order %d', [$order]);
    }
}

function check_ins(): void
{
    $config = new MonitorConfig(MonitorSchedule::crontab('*/5 * * * *'), 2, 10, 'Europe/London');
    $slug = 'send-invoices';
    $run = \Sentry\captureCheckIn($slug, CheckInStatus::inProgress(), null, $config);
    \Sentry\captureCheckIn($slug, CheckInStatus::ok(), 1.5, $config, $run);
}

/** One of each that Warder does not store, and an Event with an attachment. */
function stopped(): void
{
    $transaction = \Sentry\startTransaction(new TransactionContext('GET /cart'));
    SentrySdk::getCurrentHub()->setSpan($transaction);
    $busyUntil = microtime(true) + 0.3;
    while (microtime(true) < $busyUntil) {
        array_sum(range(1, 1000));
    }
    \Sentry\traceMetrics()->count('orders', 1);
    $transaction->finish();
    SentrySdk::getCurrentHub()->setSpan(null);
    \Sentry\withScope(function (Scope $scope): void {
        $scope->addAttachment(Attachment::fromBytes('cart.csv', "total,0\n"));
        event();
    });
}

start();
echo "ready\n";
while (($step = fgets(STDIN)) !== false) {
    (trim($step))();
    \Sentry\flush();
    echo "done\n";
}
