import { useEffect, useRef, useState } from "react";
import {
  RESOURCE_SAMPLE_INTERVAL_MS,
  ResourceSnapshot,
  sampleResources,
} from "../services/resources";
import { Task } from "../types";

/** Samples process usage only while `active`, every interval after the previous sample ends. */
export function useResourceSnapshot(active: boolean, tasks: Task[]) {
  const [snapshot, setSnapshot] = useState<ResourceSnapshot | null>(null);
  const [error, setError] = useState<string | null>(null);
  const tasksRef = useRef(tasks);
  useEffect(() => {
    tasksRef.current = tasks;
  }, [tasks]);

  useEffect(() => {
    if (!active) return;
    let disposed = false;
    let timer: ReturnType<typeof setTimeout>;
    const sample = () => {
      sampleResources(tasksRef.current)
        .then((next) => {
          if (disposed) return;
          setSnapshot(next);
          setError(null);
        })
        .catch((e: unknown) => {
          if (!disposed) setError(String(e));
        })
        .finally(() => {
          if (!disposed) timer = setTimeout(sample, RESOURCE_SAMPLE_INTERVAL_MS);
        });
    };
    sample();
    return () => {
      disposed = true;
      clearTimeout(timer);
    };
  }, [active]);

  return { snapshot, error };
}
