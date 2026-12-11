import * as Sentry from "@sentry/node";
import { nodeProfilingIntegration } from "@sentry/profiling-node";

const everything = {
  tracesSampleRate: 1,
  profileSessionSampleRate: 1,
  profileLifecycle: "trace",
  integrations: [nodeProfilingIntegration()],
};
Sentry.init({
  dsn: process.env.DSN,
  release: "shop@1.4.2",
  environment: "staging",
  ...(process.env.MODE === "everything" ? everything : {}),
});
