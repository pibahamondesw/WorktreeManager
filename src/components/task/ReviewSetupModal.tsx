import { useEffect, useRef, useSyncExternalStore } from "react";
import { getTaskSetup, subscribeTaskSetup } from "../../services/taskSetup";
import { Modal } from "../ui/Modal";
import { SetupControls, SetupStepList } from "./TaskSetupProgress";

interface ReviewSetupModalProps {
  taskId: string;
  controls: SetupControls;
  error?: string;
  onClose: () => void;
}

export function ReviewSetupModal({ taskId, controls, error, onClose }: ReviewSetupModalProps) {
  const setup = useSyncExternalStore(subscribeTaskSetup, () => getTaskSetup(taskId));
  const contentRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const previous = document.activeElement;
    contentRef.current?.focus();
    return () => {
      if (previous instanceof HTMLElement && previous.isConnected) previous.focus();
    };
  }, []);

  return (
    <Modal open onClose={onClose} title="Review setup" wide trapFocus>
      <div
        ref={contentRef}
        tabIndex={-1}
        className="px-6 py-4 text-xs text-text-secondary select-text outline-none"
      >
        {setup && <SetupStepList setup={setup} taskId={taskId} controls={controls} />}
        {error && (
          <p role="alert" className="text-danger break-words">
            {error}
          </p>
        )}
      </div>
    </Modal>
  );
}
