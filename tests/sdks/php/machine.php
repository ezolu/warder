<?php

// The SDK describes the computer in what it sends. Captures are public, so it sees a made-up one: PHP
// looks for a function in the namespace of the code that calls it first.

namespace Sentry\Integration;

function php_uname(string $mode = 'a'): string
{
    $machine = ['s' => 'Linux', 'n' => 'shop', 'r' => '6.12.0', 'v' => '#1 SMP', 'm' => 'x86_64'];

    return $machine[$mode] ?? implode(' ', $machine);
}
