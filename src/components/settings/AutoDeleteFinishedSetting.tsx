import { DEFAULT_AUTO_DELETE_FINISHED_DAYS } from "../../services/preferences";
import { DaysRuleSetting } from "./DaysRuleSetting";

export function AutoDeleteFinishedSetting({
  finishedDays,
  onChange,
}: {
  finishedDays: number | null;
  onChange: (finishedDays: number | null) => void;
}) {
  return (
    <DaysRuleSetting
      days={finishedDays}
      defaultDays={DEFAULT_AUTO_DELETE_FINISHED_DAYS}
      onChange={onChange}
      label="Delete tasks in Finished for"
      daysLabel="Days in Finished"
      suffix="days"
    >
      Deletes their worktrees and archives their notes; branches stay in each repository. Days count
      from when the task moved to Finished, its last visit or agent event, or when this setting last
      changed. Tasks with uncommitted changes or a teardown script awaiting your approval stay until
      you delete them.
    </DaysRuleSetting>
  );
}
