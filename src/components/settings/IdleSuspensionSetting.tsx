import { DEFAULT_SUSPEND_IDLE_CHATS_MINUTES } from "../../services/preferences";
import { CountRuleSetting } from "./CountRuleSetting";

export function IdleSuspensionSetting({
  minutes,
  onChange,
}: {
  minutes: number | null;
  onChange: (minutes: number | null) => void;
}) {
  return (
    <CountRuleSetting
      count={minutes}
      defaultCount={DEFAULT_SUSPEND_IDLE_CHATS_MINUTES}
      onChange={onChange}
      label="Suspend chats idle for"
      countLabel="Idle minutes"
      suffix="minutes"
      spacing="pb-6"
    >
      Stops the agent to free its memory and keeps the conversation as it is; your next message
      starts it again with the same model, effort and permissions. Chats that are working, waiting
      for you, running something in the background or with a scheduled wake-up stay on. Permissions
      you allowed for the session are asked again.
    </CountRuleSetting>
  );
}
