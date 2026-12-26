function withDownloads(h) {
  if (!h.prefetchFastPath) {
    attachFastPathSession(h);
    attachInterrupts(h);
    attachPrefetch(h);
    attachGitFastPath(h);
    attachPrefetchFastPath(h);
    attachConfirmation(h);
  }
  return h;
}
