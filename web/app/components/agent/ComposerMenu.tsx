import { useEffect, useRef, useState, type ChangeEventHandler } from "react";
import { ArrowPathIcon, ArrowsPointingInIcon, CheckIcon, CodeBracketIcon, LightBulbIcon, PaperClipIcon, PhotoIcon, PlusIcon } from "@heroicons/react/24/outline";
import { DOCUMENT_ACCEPT, IMAGE_MIME_TYPES } from "../../lib/agent-attachments";

const IMAGE_ACCEPT = Array.from(IMAGE_MIME_TYPES).join(",");

type Props = {
  images: boolean;
  files: boolean;
  attachmentDisabled: boolean;
  planDisabled: boolean;
  plan: boolean;
  compactDisabled?: boolean;
  compacting?: boolean;
  reading: boolean;
  onSelect: ChangeEventHandler<HTMLInputElement>;
  onTogglePlan: () => void;
  onCoding?: () => void;
  onCompact?: () => void;
  onOpen: () => void;
};

export function ComposerMenu({
  images,
  files,
  attachmentDisabled,
  planDisabled,
  plan,
  compactDisabled = true,
  compacting = false,
  reading,
  onSelect,
  onTogglePlan,
  onCoding,
  onCompact,
  onOpen,
}: Props) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const toggle = useRef<HTMLButtonElement>(null);
  const photo = useRef<HTMLInputElement>(null);
  const file = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (!open) return;
    const outside = (event: Event) => {
      if (!root.current?.contains(event.target as Node)) setOpen(false);
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      setOpen(false);
      toggle.current?.focus();
    };
    document.addEventListener("pointerdown", outside);
    document.addEventListener("focusin", outside);
    document.addEventListener("keydown", escape);
    return () => {
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("focusin", outside);
      document.removeEventListener("keydown", escape);
    };
  }, [open]);

  function pick(input: HTMLInputElement | null) {
    setOpen(false);
    toggle.current?.focus();
    input?.click();
  }

  return (
    <div className="agent-composer-menu" ref={root}>
      <button type="button" ref={toggle} className="agent-plus" data-testid="agent-attach"
        aria-label="添加附件与切换模式" aria-expanded={open}
        onClick={() => { if (!open) onOpen(); setOpen(!open); }}>
        {reading ? <ArrowPathIcon className="is-spinning" aria-label="正在读取附件" /> : <PlusIcon aria-hidden="true" />}
      </button>
      <input hidden ref={photo} type="file" accept={IMAGE_ACCEPT} multiple onChange={onSelect} />
      <input hidden ref={file} type="file" accept={DOCUMENT_ACCEPT} multiple onChange={onSelect} />
      {open && (
        <div className="agent-composer-options" role="group" aria-label="附件与模式">
          {images && <button type="button" disabled={attachmentDisabled} onClick={() => pick(photo.current)}>
            <PhotoIcon aria-hidden="true" />图片
          </button>}
          {files && <button type="button" disabled={attachmentDisabled} onClick={() => pick(file.current)}>
            <PaperClipIcon aria-hidden="true" />文件
          </button>}
          {(images || files) && <hr />}
          <button type="button" disabled={planDisabled} aria-pressed={plan}
            onClick={() => { setOpen(false); onTogglePlan(); }}>
            <LightBulbIcon aria-hidden="true" />计划模式
            {plan && <CheckIcon aria-hidden="true" className="agent-plan-check" />}
          </button>
          {onCoding && (
            <button type="button" disabled={planDisabled}
              onClick={() => { setOpen(false); onCoding(); }}>
              <CodeBracketIcon aria-hidden="true" />编码子代理 /coding
            </button>
          )}
          {onCompact && (
            <button type="button" disabled={compactDisabled || compacting}
              onClick={() => { setOpen(false); onCompact(); }}>
              {compacting ? <ArrowPathIcon aria-hidden="true" className="is-spinning" /> : <ArrowsPointingInIcon aria-hidden="true" />}
              压缩上下文
            </button>
          )}
        </div>
      )}
    </div>
  );
}
