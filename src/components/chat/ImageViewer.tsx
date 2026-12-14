import { useEffect, useState } from "react";
import { Size } from "./diagramView";
import { VIEWER_ACTIONS_CLASS, ViewerCloseButton, ZoomableViewer } from "./ZoomableViewer";

function useNaturalSize(src: string) {
  const [size, setSize] = useState<Size | null>(null);
  useEffect(() => {
    const image = new Image();
    image.onload = () => setSize({ width: image.naturalWidth, height: image.naturalHeight });
    image.src = src;
    return () => {
      image.onload = null;
    };
  }, [src]);
  return size;
}

export function ImageViewer({
  src,
  name,
  onClose,
}: {
  src: string;
  name: string;
  onClose: () => void;
}) {
  const size = useNaturalSize(src);
  if (!size) return null;
  return (
    <ZoomableViewer
      size={size}
      label={`Preview of ${name}`}
      zoomLabel="Image zoom"
      onClose={onClose}
      actions={
        <div className={VIEWER_ACTIONS_CLASS}>
          <ViewerCloseButton label="Close image preview" onClose={onClose} />
        </div>
      }
    >
      <img src={src} alt={name} draggable={false} className="block size-full" />
    </ZoomableViewer>
  );
}
