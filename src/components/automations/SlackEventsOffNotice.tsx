/** Slack turned off the app's events, and how to turn them on again. */
export function SlackEventsOffNotice() {
  return (
    <div role="alert" className="rounded-lg border border-warning/40 px-3 py-2 space-y-1">
      <p className="text-xs font-semibold text-warning">
        Slack turned off your Slack app&apos;s events
      </p>
      <p className="text-xs text-text-secondary select-text">
        Reactions and direct messages only fire when polling finds them, and other people&apos;s
        reactions never fire. In the app&apos;s Event Subscriptions, turn Enable Events on again,
        and keep only message.im, message.mpim and reaction_added under Subscribe to events on
        behalf of users. This notice goes away once an event arrives.
      </p>
    </div>
  );
}
