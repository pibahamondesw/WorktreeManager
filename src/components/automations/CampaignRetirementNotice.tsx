import { Button } from "../ui/Button";

export function CampaignRetirementNotice({ onMigrate }: { onMigrate: () => void }) {
  return (
    <div
      role="note"
      aria-label="Campaign retirement"
      className="mx-6 my-3 flex items-center gap-3 rounded-lg border border-warning/40 px-3 py-2 flex-shrink-0"
    >
      <div className="flex-1 min-w-0 space-y-1">
        <p className="text-xs font-semibold text-warning">Campaigns are being retired</p>
        <p className="text-xs text-text-secondary select-text">
          This one still works, but a later version will reject it. A routine can do the same work.
        </p>
      </div>
      <Button
        variant="secondary"
        size="sm"
        title="Shows the change before applying it"
        onClick={onMigrate}
      >
        Migrate to routine
      </Button>
    </div>
  );
}
