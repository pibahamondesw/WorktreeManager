import { useEffect, useState } from "react";
import { chatReadImage } from "../../services/chat";
import { ImageViewer } from "./ImageViewer";
import { LruCache } from "./lruCache";

const loadedImages = new LruCache<string>(64, 64 * 1024 * 1024);

async function loadImage(path: string) {
  const cached = loadedImages.get(path);
  if (cached) return cached;
  const image = await chatReadImage(path);
  const url = `data:${image.mediaType};base64,${image.data}`;
  loadedImages.set(path, url, url.length);
  return url;
}

type Loaded = { url: string } | { missing: true } | null;

function useImage(path: string): Loaded {
  const [loaded, setLoaded] = useState<Loaded>(() => {
    const url = loadedImages.get(path);
    return url ? { url } : null;
  });
  useEffect(() => {
    let current = true;
    loadImage(path).then(
      (url) => current && setLoaded({ url }),
      () => current && setLoaded({ missing: true })
    );
    return () => {
      current = false;
    };
  }, [path]);
  return loaded;
}

const THUMBNAIL_CLASS = "h-14 w-14 rounded-md border border-border";

function SentImage({
  path,
  name,
  onOpen,
}: {
  path: string;
  name: string;
  onOpen: (url: string) => void;
}) {
  const loaded = useImage(path);
  if (!loaded) return <div aria-label={name} className={`${THUMBNAIL_CLASS} bg-bg-secondary`} />;
  if ("missing" in loaded)
    return (
      <div
        title={`${name} is no longer available`}
        className={`${THUMBNAIL_CLASS} flex items-center justify-center px-1 text-center text-[0.625rem] text-text-muted bg-bg-secondary`}
      >
        Not available
      </div>
    );
  return (
    <button
      type="button"
      aria-label={`Preview ${name}`}
      onClick={() => onOpen(loaded.url)}
      className="block rounded-md cursor-zoom-in focus-visible:outline focus-visible:outline-accent"
    >
      <img src={loaded.url} alt={name} className={`${THUMBNAIL_CLASS} object-cover`} />
    </button>
  );
}

export function SentImages({ paths }: { paths: string[] }) {
  const [previewed, setPreviewed] = useState<{ url: string; name: string } | null>(null);
  const imageName = (index: number) => (paths.length === 1 ? "Image" : `Image ${index + 1}`);
  return (
    <>
      <ul aria-label="Sent images" className="flex flex-wrap justify-end gap-2">
        {paths.map((path, index) => (
          <li key={`${index}-${path}`}>
            <SentImage
              path={path}
              name={imageName(index)}
              onOpen={(url) => setPreviewed({ url, name: imageName(index) })}
            />
          </li>
        ))}
      </ul>
      {previewed && (
        <ImageViewer src={previewed.url} name={previewed.name} onClose={() => setPreviewed(null)} />
      )}
    </>
  );
}
