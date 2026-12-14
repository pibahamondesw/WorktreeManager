import { DiagramActions } from "./DiagramActions";
import { Size } from "./diagramView";
import { VIEWER_TOOLBAR_BUTTON } from "./viewerToolbar";
import { VIEWER_ACTIONS_CLASS, ViewerCloseButton, ZoomableViewer } from "./ZoomableViewer";

export function DiagramViewer({
  source,
  svg,
  size,
  label,
  onClose,
}: {
  source: string;
  svg: string;
  size: Size;
  label: string;
  onClose: () => void;
}) {
  return (
    <ZoomableViewer
      size={size}
      label={label}
      zoomLabel="Diagram zoom"
      onClose={onClose}
      actions={
        <DiagramActions
          source={source}
          className={VIEWER_ACTIONS_CLASS}
          buttonClassName={VIEWER_TOOLBAR_BUTTON}
        >
          <span className="mx-1 h-4 w-px bg-border" aria-hidden="true" />
          <ViewerCloseButton label="Close diagram preview" onClose={onClose} />
        </DiagramActions>
      }
    >
      <div className="size-full" dangerouslySetInnerHTML={{ __html: svg }} />
    </ZoomableViewer>
  );
}
