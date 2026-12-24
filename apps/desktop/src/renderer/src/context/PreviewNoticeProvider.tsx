import { createContext, useCallback, useContext, useEffect, useState, type ReactNode } from "react";
import { isCompiledFontPath } from "@shared/workspace/previewConversion";
import type { CompiledFontInspectionPayload } from "@shared/workspace/compiledImport";
import { CompiledFontImportDialog } from "@/components/chrome/CompiledFontImportDialog";
import { PreviewNoticeDialog } from "@/components/chrome/PreviewNoticeDialog";
import { getShiftHost } from "@/host/shiftHost";
import { useFontSession } from "@/workspace/WorkspaceContext";

const PreviewNoticeContext = createContext<(() => void) | null>(null);

export function usePreviewNotice(): () => void {
  const showPreviewNotice = useContext(PreviewNoticeContext);
  if (!showPreviewNotice) {
    throw new Error("usePreviewNotice must be used within a PreviewNoticeProvider");
  }

  return showPreviewNotice;
}

export const PreviewNoticeProvider = ({ children }: { children: ReactNode }) => {
  const session = useFontSession();
  const [previewNoticeOpen, setPreviewNoticeOpen] = useState(false);
  const [compiledLoading, setCompiledLoading] = useState(false);
  const [compiledError, setCompiledError] = useState<string | null>(null);
  const [compiledPayload, setCompiledPayload] = useState<CompiledFontInspectionPayload | null>(
    null,
  );

  const isCompiledPreview =
    session.mode === "preview" &&
    session.sourcePath !== null &&
    isCompiledFontPath(session.sourcePath);

  const showPreviewNotice = useCallback(() => {
    if (session.mode !== "preview") return;

    setPreviewNoticeOpen(true);
    if (
      session.sourcePath !== null &&
      isCompiledFontPath(session.sourcePath) &&
      session.inspectCompiledFont
    ) {
      setCompiledLoading(true);
      setCompiledError(null);
      void session
        .inspectCompiledFont()
        .then((payload) => {
          setCompiledPayload(payload);
        })
        .catch((error: unknown) => {
          setCompiledError(error instanceof Error ? error.message : String(error));
        })
        .finally(() => {
          setCompiledLoading(false);
        });
    }
  }, [session]);

  const handleSaveAsShift = useCallback(async () => {
    setPreviewNoticeOpen(false);

    try {
      await getShiftHost().commands.run("file.save");
    } catch (error) {
      console.error("preview conversion failed", error);
    }
  }, []);

  const handleImportCompiled = useCallback(async (selectedCorrectionIds: readonly string[]) => {
    setPreviewNoticeOpen(false);

    try {
      await getShiftHost().session.importCompiledPreview(selectedCorrectionIds);
    } catch (error) {
      console.error("compiled font import failed", error);
    }
  }, []);

  useEffect(
    () => session.editor.on("previewMutationAttempted", showPreviewNotice),
    [session.editor, showPreviewNotice],
  );

  return (
    <PreviewNoticeContext.Provider value={showPreviewNotice}>
      {children}
      {isCompiledPreview ? (
        <CompiledFontImportDialog
          open={previewNoticeOpen}
          loading={compiledLoading}
          error={compiledError}
          payload={compiledPayload}
          onOpenChange={setPreviewNoticeOpen}
          onImport={handleImportCompiled}
        />
      ) : (
        <PreviewNoticeDialog
          open={previewNoticeOpen}
          canConvert={session.mode === "preview" && session.canConvert}
          onOpenChange={setPreviewNoticeOpen}
          onSaveAsShift={handleSaveAsShift}
        />
      )}
    </PreviewNoticeContext.Provider>
  );
};
