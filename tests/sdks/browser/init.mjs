import * as Sentry from "@sentry/browser";

const everything = {
  tracesSampleRate: 1,
  profileSessionSampleRate: 1,
  profileLifecycle: "trace",
  replaysSessionSampleRate: 1,
  integrations: [
    Sentry.browserTracingIntegration(),
    Sentry.browserProfilingIntegration(),
    // Not compressed, so that the tests can look for personal data in it.
    Sentry.replayIntegration({ minReplayDuration: 0, useCompression: false }),
  ],
};
Sentry.init({
  dsn: DSN,
  release: "shop@1.4.2",
  environment: "staging",
  ...(MODE === "everything" ? everything : {}),
});
