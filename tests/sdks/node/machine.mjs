// The SDK describes the computer in what it sends. Captures are public, so it sees a made-up one.
import { syncBuiltinESMExports } from "node:module";
import os from "node:os";

const GB = 1024 ** 3;
const cpu = { model: "Example CPU", speed: 2000, times: { user: 0, nice: 0, sys: 0, idle: 0, irq: 0 } };
os.cpus = () => [cpu, cpu];
os.freemem = () => GB;
os.release = () => "6.12.0";
os.totalmem = () => 4 * GB;
os.uptime = () => 3600;
process.availableMemory = () => GB;
syncBuiltinESMExports();
