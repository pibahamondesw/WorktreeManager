import { DEFAULT_AUTO_SHELVE_INACTIVE_DAYS } from "../../services/preferences";
import { DaysRuleSetting } from "./DaysRuleSetting";

export function AutoShelveSetting({
  inactiveDays,
  onChange,
}: {
  inactiveDays: number | null;
  onChange: (inactiveDays: number | null) => void;
}) {
  return (
    <DaysRuleSetting
      days={inactiveDays}
      defaultDays={DEFAULT_AUTO_SHELVE_INACTIVE_DAYS}
      onChange={onChange}
      label="Move tasks inactive for"
      daysLabel="Days without activity"
      suffix="days to Finished"
    >
      Tasks whose Linear issue is done, canceled or duplicate, or where each repository has a pull
      request and all are merged or closed, move to Finished on their own. Activity is the last
      commit, visit or agent event; pinned tasks and tasks set to never move stay where they are.
    </DaysRuleSetting>
  );
}
