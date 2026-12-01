import React, { useState, useRef, useEffect } from "react";
import { useTranslation } from "react-i18next";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { commands } from "@/bindings";
import { getTranslatedModelName } from "../../lib/utils/modelTranslation";
import { useModelStore } from "../../stores/modelStore";
import ModelStatusButton from "./ModelStatusButton";
import ModelDropdown from "./ModelDropdown";
import DownloadProgressDisplay from "./DownloadProgressDisplay";
import {
  createModelStateFilter,
  type ModelStateEvent,
} from "../../lib/utils/modelStateEvents";

type ModelStatus =
  | "ready"
  | "loading"
  | "downloading"
  | "extracting"
  | "error"
  | "unloaded"
  | "none";

interface ModelSelectorProps {
  onError?: (error: string) => void;
}

const ModelSelector: React.FC<ModelSelectorProps> = ({ onError }) => {
  const { t, i18n } = useTranslation();
  const {
    models,
    currentModel,
    downloadProgress,
    downloadStats,
    extractingModels,
    selectModel,
  } = useModelStore();

  const [modelStatus, setModelStatus] = useState<ModelStatus>("unloaded");
  const [modelError, setModelError] = useState<string | null>(null);
  const [showModelDropdown, setShowModelDropdown] = useState(false);
  // Track pending model switch for optimistic display
  const [pendingModelId, setPendingModelId] = useState<string | null>(null);

  const dropdownRef = useRef<HTMLDivElement>(null);

  const displayModelId = pendingModelId || currentModel;

  // Events and status answers go through one filter, ordered by
  // generation, load attempt and phase: a status read during a load whose
  // answer arrives after `loaded` must not put the selector back on
  // Unloaded, nor a stale load's late `loading_started` keep it on Loading.
  const isCurrent = useRef(createModelStateFilter());
  const applyModelState = (state: ModelStateEvent) => {
    if (!isCurrent.current(state)) return;
    const { event_type, error } = state;
    switch (event_type) {
      case "loading_started":
        setModelStatus("loading");
        setModelError(null);
        break;
      case "loaded":
        setModelStatus("ready");
        setModelError(null);
        setPendingModelId(null);
        break;
      case "loading_failed":
        setModelStatus("error");
        setModelError(error || i18n.t("modelSelector.errors.load"));
        setPendingModelId(null);
        break;
      case "unloaded":
        setModelStatus("unloaded");
        setModelError(null);
        break;
    }
  };
  const applyRef = useRef(applyModelState);
  applyRef.current = applyModelState;

  // Resolves once the model events are heard. The status is asked only
  // after that: an event between the answer and the listener would be
  // lost (a load that finishes there would leave the selector on Loading).
  const listening = useRef<Promise<UnlistenFn> | null>(null);
  const modelEvents = () => {
    if (!listening.current) {
      listening.current = listen<ModelStateEvent>(
        "model-state-changed",
        (event) => applyRef.current(event.payload),
      );
    }
    return listening.current;
  };

  // Check model status when currentModel changes
  useEffect(() => {
    const checkStatus = async () => {
      if (currentModel) {
        try {
          await modelEvents();
          const statusResult = await commands.getTtsModelStatus();
          if (statusResult.status === "ok") {
            applyRef.current(statusResult.data);
          }
        } catch {
          setModelStatus("error");
          setModelError(i18n.t("modelSelector.errors.checkStatus"));
        }
      } else {
        setModelStatus("none");
      }
    };
    checkStatus();
  }, [currentModel]);

  useEffect(() => {
    const modelStateUnlisten = modelEvents();

    // Auto-select model when download completes (fires after extraction
    // too), only for a download the user started: the app also downloads
    // the model that reads the second language, which must not replace
    // the selected one.
    const downloadCompleteUnlisten = listen<string>(
      "model-download-complete",
      (event) => {
        const modelId = event.payload;
        if (!useModelStore.getState().takeUserDownload(modelId)) return;
        setTimeout(async () => {
          try {
            setPendingModelId(modelId);
            setModelError(null);
            setShowModelDropdown(false);
            const success = await selectModel(modelId);
            if (!success) {
              setPendingModelId(null);
            }
          } catch {
            // Ignore errors in auto-select
          }
        }, 500);
      },
    );

    // Click outside to close dropdown
    const handleClickOutside = (event: MouseEvent) => {
      if (
        dropdownRef.current &&
        !dropdownRef.current.contains(event.target as Node)
      ) {
        setShowModelDropdown(false);
      }
    };

    document.addEventListener("mousedown", handleClickOutside);

    return () => {
      document.removeEventListener("mousedown", handleClickOutside);
      listening.current = null;
      modelStateUnlisten.then((fn) => fn());
      downloadCompleteUnlisten.then((fn) => fn());
    };
  }, [selectModel]);

  const handleModelSelect = async (modelId: string) => {
    setPendingModelId(modelId);
    setModelError(null);
    setShowModelDropdown(false);
    const success = await selectModel(modelId);
    if (!success) {
      setPendingModelId(null);
      setModelStatus("error");
      setModelError(t("modelSelector.errors.switch"));
      onError?.(t("modelSelector.errors.switch"));
    }
  };

  const getModelDisplayText = (): string => {
    const extractingKeys = Object.keys(extractingModels);
    if (extractingKeys.length > 0) {
      if (extractingKeys.length === 1) {
        const modelId = extractingKeys[0];
        const model = models.find((m) => m.id === modelId);
        const modelName = model
          ? getTranslatedModelName(model, t)
          : t("modelSelector.extractingGeneric").replace("...", "");
        return t("modelSelector.extracting", { modelName });
      } else {
        return t("modelSelector.extractingMultiple", {
          count: extractingKeys.length,
        });
      }
    }

    const progressValues = Object.values(downloadProgress);
    if (progressValues.length > 0) {
      if (progressValues.length === 1) {
        const progress = progressValues[0];
        const percentage = Math.max(
          0,
          Math.min(100, Math.round(progress.percentage)),
        );
        return t("modelSelector.downloading", { percentage });
      } else {
        return t("modelSelector.downloadingMultiple", {
          count: progressValues.length,
        });
      }
    }

    const currentModelInfo = models.find((m) => m.id === displayModelId);

    switch (modelStatus) {
      case "ready":
        return currentModelInfo
          ? getTranslatedModelName(currentModelInfo, t)
          : t("modelSelector.modelReady");
      case "loading":
        return currentModelInfo
          ? t("modelSelector.loading", {
              modelName: getTranslatedModelName(currentModelInfo, t),
            })
          : t("modelSelector.loadingGeneric");
      case "extracting":
        return currentModelInfo
          ? t("modelSelector.extracting", {
              modelName: getTranslatedModelName(currentModelInfo, t),
            })
          : t("modelSelector.extractingGeneric");
      case "error":
        return modelError || t("modelSelector.modelError");
      case "unloaded":
        return currentModelInfo
          ? getTranslatedModelName(currentModelInfo, t)
          : t("modelSelector.modelUnloaded");
      case "none":
        return t("modelSelector.noModelDownloadRequired");
      default:
        return currentModelInfo
          ? getTranslatedModelName(currentModelInfo, t)
          : t("modelSelector.modelUnloaded");
    }
  };

  // Derive display status from model status + store state
  const getDisplayStatus = (): ModelStatus => {
    if (Object.keys(extractingModels).length > 0) return "extracting";
    if (Object.keys(downloadProgress).length > 0) return "downloading";
    return modelStatus;
  };

  return (
    <>
      {/* Model Status and Switcher */}
      <div className="relative" ref={dropdownRef}>
        <ModelStatusButton
          status={getDisplayStatus()}
          displayText={getModelDisplayText()}
          isDropdownOpen={showModelDropdown}
          onClick={() => setShowModelDropdown(!showModelDropdown)}
        />

        {/* Model Dropdown */}
        {showModelDropdown && (
          <ModelDropdown
            models={models}
            currentModelId={displayModelId}
            onModelSelect={handleModelSelect}
          />
        )}
      </div>

      {/* Download Progress Bar for Models */}
      <DownloadProgressDisplay
        downloadProgress={downloadProgress}
        downloadStats={downloadStats}
      />
    </>
  );
};

export default ModelSelector;
