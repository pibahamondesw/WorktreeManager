import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { SLACK_EVENTS_OFF_EVENT, slackEventsOff } from "../services/slack";

/** Whether Slack turned off the app's events, kept up to date as the app finds out. */
export function useSlackEventsOff() {
  const [off, setOff] = useState(false);

  useEffect(() => {
    let active = true;
    const unlisten = listen<boolean>(SLACK_EVENTS_OFF_EVENT, ({ payload }) => setOff(payload));
    slackEventsOff().then(
      (current) => active && setOff(current),
      () => undefined
    );
    return () => {
      active = false;
      void unlisten.then((stop) => stop()).catch(() => undefined);
    };
  }, []);

  return off;
}
