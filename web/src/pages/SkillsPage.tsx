import { useEffect, useMemo, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import {
  AlertTriangle,
  Bot,
  BookOpen,
  Code2,
  FileCode,
  FilePlus2,
  FileText,
  FolderOpen,
  Loader2,
  Plus,
  Save,
  Search,
  SlidersHorizontal,
  Trash2,
  X,
} from "lucide-react";
import {
  api,
  extractErrorMessage,
  type AuthStatusResponse,
  type SkillDetailResponse,
  type SkillFileInput,
  type SkillSummaryResponse,
} from "@/api/client";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";

interface MetadataEntry {
  key: string;
  value: string;
}

const SKILL_NAME_RE = /^[a-z0-9](?:[a-z0-9]|-(?!-)){0,62}[a-z0-9]$|^[a-z0-9]$/;

function validateSkillNameClient(name: string): string | null {
  const trimmed = name.trim();
  if (!trimmed) return "Skill name is required.";
  if (trimmed.length > 64) return "Skill name must be at most 64 characters.";
  if (!SKILL_NAME_RE.test(trimmed)) {
    return "Use lowercase letters (a-z), digits (0-9), and single hyphens only (no leading/trailing hyphen).";
  }
  return null;
}

function formatYamlScalar(value: string): string {
  const needsQuotes =
    value.length === 0 ||
    /^[\s\-?:,[\]{}#&*!|>'"%@`]/.test(value) ||
    /[\s]$/.test(value) ||
    /[:#\n\r\t"]/.test(value) ||
    /^(true|false|null|~|yes|no)$/i.test(value);
  if (!needsQuotes) return value;
  const escaped = value
    .replace(/\\/g, "\\\\")
    .replace(/"/g, '\\"')
    .replace(/\n/g, "\\n")
    .replace(/\r/g, "\\r")
    .replace(/\t/g, "\\t");
  return `"${escaped}"`;
}

function buildRawSkillMd(fields: {
  name: string;
  description: string;
  license: string;
  compatibility: string;
  metadata: MetadataEntry[];
  body: string;
}): string {
  const lines = ["---"];
  lines.push(`name: ${formatYamlScalar(fields.name.trim())}`);
  lines.push(`description: ${formatYamlScalar(fields.description.trim())}`);
  if (fields.license.trim()) {
    lines.push(`license: ${formatYamlScalar(fields.license.trim())}`);
  }
  if (fields.compatibility.trim()) {
    lines.push(`compatibility: ${formatYamlScalar(fields.compatibility.trim())}`);
  }
  const cleanMeta = fields.metadata.filter((m) => m.key.trim().length > 0);
  if (cleanMeta.length > 0) {
    lines.push("metadata:");
    for (const entry of cleanMeta) {
      lines.push(`  ${formatYamlScalar(entry.key.trim())}: ${formatYamlScalar(entry.value)}`);
    }
  }
  lines.push("---");
  const bodyTrim = fields.body.trim();
  return bodyTrim ? `${lines.join("\n")}\n\n${bodyTrim}\n` : `${lines.join("\n")}\n`;
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  return `${(bytes / 1024).toFixed(1)} KB`;
}

interface SkillsPageProps {
  auth: AuthStatusResponse;
  initialSkillId?: string;
}

export function SkillsPage({ initialSkillId }: SkillsPageProps) {
  const qc = useQueryClient();
  const navigate = useNavigate();

  const [search, setSearch] = useState("");
  const [selectedSkillId, setSelectedSkillId] = useState<string | null>(initialSkillId ?? null);
  const [isCreating, setIsCreating] = useState(false);

  // Editor state
  const [editorMode, setEditorMode] = useState<"guided" | "raw">("guided");
  const [name, setName] = useState("");
  const [description, setDescription] = useState("");
  const [license, setLicense] = useState("");
  const [compatibility, setCompatibility] = useState("");
  const [metadata, setMetadata] = useState<MetadataEntry[]>([]);
  const [body, setBody] = useState("");
  const [rawSkillMd, setRawSkillMd] = useState("");
  const [stagedFiles, setStagedFiles] = useState<SkillFileInput[]>([]);
  const [saving, setSaving] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const [saveNotice, setSaveNotice] = useState<string | null>(null);

  // Extra resource file editor state
  const [activeFilePath, setActiveFilePath] = useState<string | null>(null);
  const [activeFileContent, setActiveFileContent] = useState("");
  const [loadingFile, setLoadingFile] = useState(false);
  const [savingFile, setSavingFile] = useState(false);
  const [fileError, setFileError] = useState<string | null>(null);
  const [addingFile, setAddingFile] = useState(false);
  const [newFilePath, setNewFilePath] = useState("");
  const [newFileContent, setNewFileContent] = useState("");

  // Delete confirmation modal
  const [confirmDeleteSkill, setConfirmDeleteSkill] = useState<SkillSummaryResponse | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);

  useEffect(() => {
    if (initialSkillId) {
      setSelectedSkillId(initialSkillId);
      setIsCreating(false);
    }
  }, [initialSkillId]);

  const skillsQuery = useQuery({
    queryKey: ["skills"],
    queryFn: async () => {
      const { data, error } = await api.GET("/api/skills");
      if (error) throw error;
      return data ?? [];
    },
  });

  const skills = skillsQuery.data ?? [];

  const filteredSkills = useMemo(() => {
    const q = search.trim().toLowerCase();
    if (!q) return skills;
    return skills.filter(
      (s) =>
        s.name.toLowerCase().includes(q) || s.description.toLowerCase().includes(q),
    );
  }, [skills, search]);

  const detailQuery = useQuery({
    queryKey: ["skills", selectedSkillId],
    enabled: Boolean(selectedSkillId) && !isCreating,
    queryFn: async () => {
      const { data, error } = await api.GET("/api/skills/{id}", {
        params: { path: { id: selectedSkillId! } },
      });
      if (error) throw error;
      return data ?? null;
    },
  });

  const activeDetail: SkillDetailResponse | null = !isCreating ? (detailQuery.data ?? null) : null;

  // Hydrate editor whenever selected skill detail loads or changes
  useEffect(() => {
    if (isCreating) return;
    if (!activeDetail) return;
    setName(activeDetail.name);
    setDescription(activeDetail.description);
    setLicense(activeDetail.license ?? "");
    setCompatibility(activeDetail.compatibility ?? "");
    setMetadata(
      Object.entries(activeDetail.metadata ?? {}).map(([key, value]) => ({ key, value })),
    );
    setBody(activeDetail.body);
    setRawSkillMd(activeDetail.raw_skill_md);
    setFormError(null);
    setSaveNotice(null);
  }, [activeDetail, isCreating]);

  function startCreateNew() {
    setIsCreating(true);
    setSelectedSkillId(null);
    setEditorMode("guided");
    setName("");
    setDescription("");
    setLicense("");
    setCompatibility("");
    setMetadata([]);
    setBody("# Instructions\n\nDescribe the step-by-step workflow for this skill.\n");
    setRawSkillMd(
      buildRawSkillMd({
        name: "my-skill",
        description: "Describe what this skill does and when the bot should use it.",
        license: "",
        compatibility: "",
        metadata: [],
        body: "# Instructions\n\nDescribe the step-by-step workflow for this skill.\n",
      }),
    );
    setStagedFiles([]);
    setActiveFilePath(null);
    setAddingFile(false);
    setFileError(null);
    setFormError(null);
    setSaveNotice(null);
    void navigate({ to: "/settings/skills", search: {}, replace: true });
  }

  function selectSkill(skill: SkillSummaryResponse) {
    setIsCreating(false);
    setSelectedSkillId(skill.id);
    setActiveFilePath(null);
    setAddingFile(false);
    setFileError(null);
    setFormError(null);
    setSaveNotice(null);
    void navigate({ to: "/settings/skills", search: { skill: skill.id }, replace: true });
  }

  function handleSwitchMode(next: "guided" | "raw") {
    if (next === editorMode) return;
    if (next === "raw") {
      setRawSkillMd(
        buildRawSkillMd({
          name,
          description,
          license,
          compatibility,
          metadata,
          body,
        }),
      );
    }
    setEditorMode(next);
    setFormError(null);
  }

  async function handleSaveSkill(e: React.FormEvent) {
    e.preventDefault();
    setFormError(null);
    setSaveNotice(null);

    if (editorMode === "guided") {
      const nameErr = validateSkillNameClient(name);
      if (nameErr) {
        setFormError(nameErr);
        return;
      }
      if (!description.trim()) {
        setFormError("Description is required.");
        return;
      }
    } else if (!rawSkillMd.trim()) {
      setFormError("SKILL.md content cannot be empty.");
      return;
    }

    const metaRecord: Record<string, string> = {};
    for (const m of metadata) {
      const k = m.key.trim();
      if (k) metaRecord[k] = m.value;
    }

    setSaving(true);
    try {
      if (isCreating) {
        const payload =
          editorMode === "raw"
            ? { raw_skill_md: rawSkillMd, files: stagedFiles }
            : {
                name: name.trim(),
                description: description.trim(),
                license: license.trim() || null,
                compatibility: compatibility.trim() || null,
                metadata: metaRecord,
                body,
                files: stagedFiles,
              };
        const { data, error } = await api.POST("/api/skills", { body: payload });
        if (error || !data) {
          setFormError(await extractErrorMessage(error, "Failed to create skill"));
          return;
        }
        await qc.invalidateQueries({ queryKey: ["skills"] });
        qc.setQueryData(["skills", data.id], data);
        setIsCreating(false);
        setSelectedSkillId(data.id);
        setStagedFiles([]);
        setSaveNotice("Skill created in platform library.");
        void navigate({ to: "/settings/skills", search: { skill: data.id }, replace: true });
      } else if (selectedSkillId) {
        const payload =
          editorMode === "raw"
            ? { raw_skill_md: rawSkillMd }
            : {
                name: name.trim(),
                description: description.trim(),
                license: license.trim() || null,
                compatibility: compatibility.trim() || null,
                metadata: metaRecord,
                body,
              };
        const { data, error } = await api.PATCH("/api/skills/{id}", {
          params: { path: { id: selectedSkillId } },
          body: payload,
        });
        if (error || !data) {
          setFormError(await extractErrorMessage(error, "Failed to update skill"));
          return;
        }
        qc.setQueryData(["skills", data.id], data);
        await qc.invalidateQueries({ queryKey: ["skills"] });
        await qc.invalidateQueries({ queryKey: ["bots"] });
        setSaveNotice(
          data.attached_bots.length > 0
            ? `Saved and synced to ${data.attached_bots.length} bot${data.attached_bots.length === 1 ? "" : "s"}.`
            : "Saved.",
        );
      }
    } finally {
      setSaving(false);
    }
  }

  async function openExtraFile(path: string) {
    setFileError(null);
    setAddingFile(false);
    if (isCreating) {
      const staged = stagedFiles.find((f) => f.path === path);
      if (staged) {
        setActiveFilePath(staged.path);
        setActiveFileContent(staged.content);
      }
      return;
    }
    if (!selectedSkillId) return;
    setLoadingFile(true);
    setActiveFilePath(path);
    try {
      const { data, error } = await api.GET("/api/skills/{id}/files", {
        params: { path: { id: selectedSkillId }, query: { path } },
      });
      if (error || !data) {
        setFileError(await extractErrorMessage(error, "Failed to read file"));
        setActiveFileContent("");
        return;
      }
      setActiveFileContent(data.content);
    } finally {
      setLoadingFile(false);
    }
  }

  async function handleSaveActiveFile() {
    if (!activeFilePath) return;
    setFileError(null);
    if (isCreating) {
      setStagedFiles((prev) =>
        prev.map((f) => (f.path === activeFilePath ? { ...f, content: activeFileContent } : f)),
      );
      setSaveNotice(`Updated staged file ${activeFilePath}.`);
      return;
    }
    if (!selectedSkillId) return;
    setSavingFile(true);
    try {
      const { data, error } = await api.PUT("/api/skills/{id}/files", {
        params: { path: { id: selectedSkillId } },
        body: { path: activeFilePath, content: activeFileContent },
      });
      if (error || !data) {
        setFileError(await extractErrorMessage(error, "Failed to save file"));
        return;
      }
      qc.setQueryData(["skills", selectedSkillId], data);
      await qc.invalidateQueries({ queryKey: ["skills"] });
      setSaveNotice(`Saved ${activeFilePath} and synced attached bots.`);
    } finally {
      setSavingFile(false);
    }
  }

  async function handleAddExtraFile(e: React.FormEvent) {
    e.preventDefault();
    setFileError(null);
    const trimmedPath = newFilePath.trim();
    if (!trimmedPath) {
      setFileError("File path is required (e.g. scripts/extract.py or references/guide.md).");
      return;
    }
    if (isCreating) {
      setStagedFiles((prev) => {
        const rest = prev.filter((f) => f.path !== trimmedPath);
        return [...rest, { path: trimmedPath, content: newFileContent }].sort((a, b) =>
          a.path.localeCompare(b.path),
        );
      });
      setAddingFile(false);
      setNewFilePath("");
      setNewFileContent("");
      setActiveFilePath(trimmedPath);
      setActiveFileContent(newFileContent);
      return;
    }
    if (!selectedSkillId) return;
    setSavingFile(true);
    try {
      const { data, error } = await api.PUT("/api/skills/{id}/files", {
        params: { path: { id: selectedSkillId } },
        body: { path: trimmedPath, content: newFileContent },
      });
      if (error || !data) {
        setFileError(await extractErrorMessage(error, "Failed to add file"));
        return;
      }
      qc.setQueryData(["skills", selectedSkillId], data);
      await qc.invalidateQueries({ queryKey: ["skills"] });
      setAddingFile(false);
      setNewFilePath("");
      setNewFileContent("");
      setActiveFilePath(trimmedPath);
      setActiveFileContent(newFileContent);
      setSaveNotice(`Added ${trimmedPath} and synced attached bots.`);
    } finally {
      setSavingFile(false);
    }
  }

  async function handleDeleteExtraFile(path: string) {
    setFileError(null);
    if (isCreating) {
      setStagedFiles((prev) => prev.filter((f) => f.path !== path));
      if (activeFilePath === path) setActiveFilePath(null);
      return;
    }
    if (!selectedSkillId) return;
    setSavingFile(true);
    try {
      const { data, error } = await api.DELETE("/api/skills/{id}/files", {
        params: { path: { id: selectedSkillId }, query: { path } },
      });
      if (error || !data) {
        setFileError(await extractErrorMessage(error, "Failed to delete file"));
        return;
      }
      qc.setQueryData(["skills", selectedSkillId], data);
      await qc.invalidateQueries({ queryKey: ["skills"] });
      if (activeFilePath === path) setActiveFilePath(null);
      setSaveNotice(`Removed ${path} and synced attached bots.`);
    } finally {
      setSavingFile(false);
    }
  }

  async function handleConfirmDeleteSkill() {
    if (!confirmDeleteSkill || deleting) return;
    const target = confirmDeleteSkill;
    setDeleteError(null);
    setDeleting(true);
    try {
      await qc.cancelQueries({ queryKey: ["skills", target.id] });
      const { error } = await api.DELETE("/api/skills/{id}", {
        params: { path: { id: target.id } },
      });
      if (error) {
        setDeleteError(await extractErrorMessage(error, "Failed to delete skill"));
        return;
      }
      qc.removeQueries({ queryKey: ["skills", target.id] });
      if (selectedSkillId === target.id) {
        setSelectedSkillId(null);
        setActiveFilePath(null);
        await navigate({ to: "/settings/skills", search: {}, replace: true });
      }
      setConfirmDeleteSkill(null);
      await qc.invalidateQueries({ queryKey: ["skills"], exact: true });
      await qc.invalidateQueries({ queryKey: ["bots"] });
    } finally {
      setDeleting(false);
    }
  }

  const displayedFiles = isCreating
    ? stagedFiles.map((f) => ({ path: f.path, size_bytes: f.content.length }))
    : (activeDetail?.files ?? []);

  const currentSummary = skills.find((s) => s.id === selectedSkillId) ?? null;

  return (
    <div className="max-w-6xl mx-auto p-4 sm:p-6 space-y-5" data-testid="skills-page">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h1 className="text-lg font-semibold flex items-center gap-2">
            <BookOpen className="h-5 w-5 text-primary" />
            Skills Library
          </h1>
          <p className="text-xs text-muted-foreground mt-0.5">
            Create and manage reusable Agent Skills (SKILL.md + scripts, references, and assets).
            Attach skills to individual bots to copy them into each bot&apos;s workspace.
          </p>
        </div>
        <Button size="sm" onClick={startCreateNew} data-testid="new-skill-btn">
          <Plus className="h-4 w-4 mr-1" />
          New Skill
        </Button>
      </div>

      <div className="grid grid-cols-1 lg:grid-cols-12 gap-4 items-start">
        {/* Skill List */}
        <Card className="lg:col-span-4">
          <CardHeader className="pb-3 space-y-2">
            <div className="flex items-center justify-between gap-2">
              <CardTitle className="text-sm">Platform Skills ({skills.length})</CardTitle>
            </div>
            <div className="relative">
              <Search className="h-3.5 w-3.5 text-muted-foreground absolute left-2.5 top-1/2 -translate-y-1/2" />
              <Input
                value={search}
                onChange={(e) => setSearch(e.target.value)}
                placeholder="Filter skills..."
                className="pl-8 h-8 text-xs"
                data-testid="skills-search-input"
              />
            </div>
          </CardHeader>
          <CardContent className="space-y-1.5 max-h-[65vh] overflow-y-auto">
            {skillsQuery.isLoading ? (
              <div className="flex items-center justify-center py-6 text-xs text-muted-foreground gap-2">
                <Loader2 className="h-4 w-4 animate-spin" />
                Loading skills...
              </div>
            ) : filteredSkills.length === 0 ? (
              <div className="text-center py-6 space-y-2">
                <p className="text-xs text-muted-foreground">
                  {skills.length === 0
                    ? "No skills yet. Create your first Agent Skill to share instructions across bots."
                    : "No skills match your filter."}
                </p>
                {skills.length === 0 ? (
                  <Button size="sm" variant="outline" onClick={startCreateNew}>
                    <Plus className="h-3.5 w-3.5 mr-1" />
                    Create Skill
                  </Button>
                ) : null}
              </div>
            ) : (
              filteredSkills.map((skill) => {
                const isSelected = !isCreating && selectedSkillId === skill.id;
                return (
                  <div
                    key={skill.id}
                    className={`group rounded-lg border p-2.5 transition-colors ${
                      isSelected
                        ? "border-primary bg-primary/5"
                        : "hover:bg-accent/50 border-border"
                    }`}
                    data-testid={`skill-list-item-${skill.name}`}
                  >
                    <div className="flex items-start justify-between gap-2">
                      <button
                        type="button"
                        onClick={() => selectSkill(skill)}
                        className="flex-1 min-w-0 text-left cursor-pointer space-y-1"
                      >
                        <div className="flex items-center gap-1.5 min-w-0">
                          <span className="font-mono text-xs font-semibold truncate">
                            {skill.name}
                          </span>
                        </div>
                        <p className="text-[11px] text-muted-foreground line-clamp-2 break-words">
                          {skill.description}
                        </p>
                        <div className="flex flex-wrap items-center gap-1.5 pt-0.5">
                          <Badge variant="outline" className="text-[10px] px-1.5 py-0">
                            <Bot className="h-2.5 w-2.5 mr-1" />
                            {skill.attached_bots.length} bot
                            {skill.attached_bots.length === 1 ? "" : "s"}
                          </Badge>
                          {skill.file_count > 0 ? (
                            <Badge variant="secondary" className="text-[10px] px-1.5 py-0">
                              <FolderOpen className="h-2.5 w-2.5 mr-1" />
                              {skill.file_count} file{skill.file_count === 1 ? "" : "s"}
                            </Badge>
                          ) : null}
                        </div>
                      </button>
                      <Button
                        type="button"
                        variant="ghost"
                        size="icon"
                        className="h-6 w-6 shrink-0 opacity-60 hover:opacity-100 hover:text-destructive"
                        aria-label={`Delete ${skill.name}`}
                        data-testid={`delete-skill-btn-${skill.name}`}
                        onClick={() => {
                          setDeleteError(null);
                          setConfirmDeleteSkill(skill);
                        }}
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                      </Button>
                    </div>
                  </div>
                );
              })
            )}
          </CardContent>
        </Card>

        {/* Skill Editor */}
        <div className="lg:col-span-8 space-y-4">
          {!isCreating && !selectedSkillId ? (
            <Card>
              <CardContent className="py-12 text-center space-y-3">
                <BookOpen className="h-10 w-10 mx-auto text-muted-foreground/50" />
                <div className="space-y-1">
                  <p className="text-sm font-medium">Select a skill to edit or create a new one</p>
                  <p className="text-xs text-muted-foreground max-w-md mx-auto">
                    Skills live in your platform library first. Enable them per bot in Bot Settings
                    or the bot&apos;s Skills tab to copy them into the bot workspace.
                  </p>
                </div>
                <Button size="sm" onClick={startCreateNew}>
                  <Plus className="h-4 w-4 mr-1" />
                  Create Skill
                </Button>
              </CardContent>
            </Card>
          ) : !isCreating && detailQuery.isLoading ? (
            <Card>
              <CardContent className="py-12 flex items-center justify-center gap-2 text-xs text-muted-foreground">
                <Loader2 className="h-4 w-4 animate-spin" />
                Loading skill...
              </CardContent>
            </Card>
          ) : (
            <>
              <Card>
                <CardHeader className="pb-3">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div>
                      <CardTitle className="text-sm font-semibold">
                        {isCreating ? "Create New Skill" : activeDetail?.name ?? "Edit Skill"}
                      </CardTitle>
                      <CardDescription className="text-xs">
                        {isCreating
                          ? "Define SKILL.md frontmatter and Markdown instructions."
                          : activeDetail && activeDetail.attached_bots.length > 0
                            ? `Attached to ${activeDetail.attached_bots.map((b) => b.name).join(", ")}. Changes sync automatically.`
                            : "Not attached to any bot yet."}
                      </CardDescription>
                    </div>
                    <div className="flex items-center gap-1.5">
                      <div className="inline-flex rounded-md border p-0.5 bg-muted/40">
                        <Button
                          type="button"
                          size="sm"
                          variant={editorMode === "guided" ? "secondary" : "ghost"}
                          className="h-7 px-2 text-xs"
                          data-testid="skill-mode-guided"
                          onClick={() => handleSwitchMode("guided")}
                        >
                          <SlidersHorizontal className="h-3 w-3 mr-1" />
                          Guided
                        </Button>
                        <Button
                          type="button"
                          size="sm"
                          variant={editorMode === "raw" ? "secondary" : "ghost"}
                          className="h-7 px-2 text-xs"
                          data-testid="skill-mode-raw"
                          onClick={() => handleSwitchMode("raw")}
                        >
                          <Code2 className="h-3 w-3 mr-1" />
                          Raw SKILL.md
                        </Button>
                      </div>
                      {!isCreating && currentSummary ? (
                        <Button
                          type="button"
                          size="sm"
                          variant="outline"
                          className="h-8 text-xs text-destructive hover:text-destructive"
                          data-testid="skill-editor-delete-btn"
                          onClick={() => {
                            setDeleteError(null);
                            setConfirmDeleteSkill(currentSummary);
                          }}
                        >
                          <Trash2 className="h-3.5 w-3.5 mr-1" />
                          Delete
                        </Button>
                      ) : null}
                    </div>
                  </div>
                </CardHeader>
                <CardContent>
                  <form onSubmit={handleSaveSkill} className="space-y-3" data-testid="skill-form">
                    {editorMode === "guided" ? (
                      <>
                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
                          <div className="space-y-1">
                            <label
                              className="text-xs font-medium text-muted-foreground"
                              htmlFor="skill-name"
                            >
                              Name (slug) *
                            </label>
                            <Input
                              id="skill-name"
                              data-testid="skill-name-input"
                              placeholder="e.g. pdf-processing"
                              className="font-mono text-xs"
                              value={name}
                              onChange={(e) => setName(e.target.value)}
                              required
                            />
                            <p className="text-[11px] text-muted-foreground">
                              Lowercase letters, digits, hyphens (1–64 chars). Used for /
                              {name.trim() || "skill-name"}.
                            </p>
                          </div>
                          <div className="space-y-1">
                            <label
                              className="text-xs font-medium text-muted-foreground"
                              htmlFor="skill-license"
                            >
                              License (optional)
                            </label>
                            <Input
                              id="skill-license"
                              data-testid="skill-license-input"
                              placeholder="e.g. Apache-2.0"
                              className="text-xs"
                              value={license}
                              onChange={(e) => setLicense(e.target.value)}
                            />
                          </div>
                        </div>

                        <div className="space-y-1">
                          <label
                            className="text-xs font-medium text-muted-foreground"
                            htmlFor="skill-description"
                          >
                            Description *
                          </label>
                          <Textarea
                            id="skill-description"
                            data-testid="skill-description-input"
                            rows={2}
                            placeholder="Describe what this skill does and when the bot should activate it..."
                            className="text-xs"
                            value={description}
                            onChange={(e) => setDescription(e.target.value)}
                            required
                          />
                        </div>

                        <div className="space-y-1">
                          <label
                            className="text-xs font-medium text-muted-foreground"
                            htmlFor="skill-compatibility"
                          >
                            Compatibility (optional)
                          </label>
                          <Input
                            id="skill-compatibility"
                            data-testid="skill-compatibility-input"
                            placeholder="e.g. Requires python3, git, or internet access"
                            className="text-xs"
                            value={compatibility}
                            onChange={(e) => setCompatibility(e.target.value)}
                          />
                        </div>

                        {/* Metadata key/value editor */}
                        <div className="space-y-1.5">
                          <div className="flex items-center justify-between">
                            <span className="text-xs font-medium text-muted-foreground">
                              Metadata (optional key/value pairs)
                            </span>
                            <Button
                              type="button"
                              size="sm"
                              variant="ghost"
                              className="h-6 px-2 text-xs"
                              onClick={() =>
                                setMetadata((prev) => [...prev, { key: "", value: "" }])
                              }
                            >
                              <Plus className="h-3 w-3 mr-1" />
                              Add field
                            </Button>
                          </div>
                          {metadata.length > 0 ? (
                            <div className="space-y-1.5">
                              {metadata.map((entry, idx) => (
                                <div key={idx} className="flex items-center gap-2">
                                  <Input
                                    value={entry.key}
                                    onChange={(e) =>
                                      setMetadata((prev) =>
                                        prev.map((m, i) =>
                                          i === idx ? { ...m, key: e.target.value } : m,
                                        ),
                                      )
                                    }
                                    placeholder="key (e.g. author)"
                                    className="h-8 text-xs font-mono"
                                  />
                                  <Input
                                    value={entry.value}
                                    onChange={(e) =>
                                      setMetadata((prev) =>
                                        prev.map((m, i) =>
                                          i === idx ? { ...m, value: e.target.value } : m,
                                        ),
                                      )
                                    }
                                    placeholder="value"
                                    className="h-8 text-xs"
                                  />
                                  <Button
                                    type="button"
                                    size="icon"
                                    variant="ghost"
                                    className="h-8 w-8 shrink-0"
                                    onClick={() =>
                                      setMetadata((prev) => prev.filter((_, i) => i !== idx))
                                    }
                                    aria-label="Remove metadata field"
                                  >
                                    <X className="h-3.5 w-3.5" />
                                  </Button>
                                </div>
                              ))}
                            </div>
                          ) : null}
                        </div>

                        <div className="space-y-1">
                          <label
                            className="text-xs font-medium text-muted-foreground"
                            htmlFor="skill-body"
                          >
                            Instructions (SKILL.md Markdown body)
                          </label>
                          <Textarea
                            id="skill-body"
                            data-testid="skill-body-input"
                            rows={10}
                            className="font-mono text-xs leading-relaxed"
                            placeholder="# Skill Instructions&#10;&#10;Step-by-step instructions, examples, and references to files in scripts/ or references/."
                            value={body}
                            onChange={(e) => setBody(e.target.value)}
                          />
                        </div>
                      </>
                    ) : (
                      <div className="space-y-1">
                        <label
                          className="text-xs font-medium text-muted-foreground"
                          htmlFor="skill-raw-md"
                        >
                          Raw SKILL.md (YAML frontmatter + Markdown)
                        </label>
                        <Textarea
                          id="skill-raw-md"
                          data-testid="skill-raw-input"
                          rows={18}
                          className="font-mono text-xs leading-relaxed"
                          value={rawSkillMd}
                          onChange={(e) => setRawSkillMd(e.target.value)}
                        />
                      </div>
                    )}

                    {formError ? (
                      <p className="text-xs text-destructive" role="alert" data-testid="skill-form-error">
                        {formError}
                      </p>
                    ) : null}
                    {saveNotice ? (
                      <p className="text-xs text-emerald-600 dark:text-emerald-400" data-testid="skill-save-notice">
                        {saveNotice}
                      </p>
                    ) : null}

                    <div className="flex justify-end gap-2 pt-1">
                      <Button type="submit" size="sm" disabled={saving} data-testid="skill-save-btn">
                        {saving ? (
                          <Loader2 className="h-3.5 w-3.5 mr-1 animate-spin" />
                        ) : (
                          <Save className="h-3.5 w-3.5 mr-1" />
                        )}
                        {saving ? "Saving..." : isCreating ? "Create Skill" : "Save Changes"}
                      </Button>
                    </div>
                  </form>
                </CardContent>
              </Card>

              {/* Extra Supporting Files Manager */}
              <Card data-testid="skill-files-card">
                <CardHeader className="pb-3">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div>
                      <CardTitle className="text-sm flex items-center gap-1.5">
                        <FolderOpen className="h-4 w-4 text-muted-foreground" />
                        Supporting Files ({displayedFiles.length})
                      </CardTitle>
                      <CardDescription className="text-xs">
                        Optional scripts, references, and assets bundled with this skill directory
                        (loaded on demand via read_skill_resource or mirrored to Computer sandboxes).
                      </CardDescription>
                    </div>
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      className="h-7 text-xs"
                      data-testid="skill-add-file-btn"
                      onClick={() => {
                        setAddingFile(true);
                        setActiveFilePath(null);
                        setFileError(null);
                        setNewFilePath("references/");
                        setNewFileContent("");
                      }}
                    >
                      <FilePlus2 className="h-3.5 w-3.5 mr-1" />
                      Add File
                    </Button>
                  </div>
                </CardHeader>
                <CardContent className="space-y-3">
                  {fileError ? (
                    <p className="text-xs text-destructive" role="alert">
                      {fileError}
                    </p>
                  ) : null}

                  {displayedFiles.length === 0 && !addingFile ? (
                    <p className="text-xs text-muted-foreground">
                      No supporting files yet. Add files under <code>scripts/</code>,{" "}
                      <code>references/</code>, or <code>assets/</code>.
                    </p>
                  ) : (
                    <div className="space-y-1">
                      {displayedFiles.map((f) => (
                        <div
                          key={f.path}
                          className={`flex items-center justify-between gap-2 rounded-md border px-2.5 py-1.5 text-xs ${
                            activeFilePath === f.path
                              ? "border-primary bg-primary/5"
                              : "bg-muted/20 hover:bg-accent/50"
                          }`}
                          data-testid={`skill-file-row-${f.path}`}
                        >
                          <button
                            type="button"
                            onClick={() => void openExtraFile(f.path)}
                            className="flex flex-1 items-center gap-2 min-w-0 text-left cursor-pointer"
                          >
                            {f.path.startsWith("scripts/") ? (
                              <FileCode className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
                            ) : (
                              <FileText className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
                            )}
                            <span className="font-mono truncate">{f.path}</span>
                            <span className="text-[10px] text-muted-foreground shrink-0">
                              {formatBytes(f.size_bytes)}
                            </span>
                          </button>
                          <Button
                            type="button"
                            size="icon"
                            variant="ghost"
                            className="h-6 w-6 text-muted-foreground hover:text-destructive shrink-0"
                            aria-label={`Delete ${f.path}`}
                            disabled={savingFile}
                            onClick={() => void handleDeleteExtraFile(f.path)}
                          >
                            <Trash2 className="h-3 w-3" />
                          </Button>
                        </div>
                      ))}
                    </div>
                  )}

                  {addingFile ? (
                    <form
                      onSubmit={handleAddExtraFile}
                      className="rounded-lg border bg-muted/20 p-3 space-y-2.5"
                      data-testid="skill-new-file-form"
                    >
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <span className="text-xs font-medium">New Supporting File</span>
                        <div className="flex items-center gap-1">
                          {["scripts/", "references/", "assets/"].map((prefix) => (
                            <Button
                              key={prefix}
                              type="button"
                              size="sm"
                              variant="outline"
                              className="h-6 px-1.5 text-[10px] font-mono"
                              onClick={() => setNewFilePath(prefix)}
                            >
                              {prefix}
                            </Button>
                          ))}
                        </div>
                      </div>
                      <Input
                        value={newFilePath}
                        onChange={(e) => setNewFilePath(e.target.value)}
                        placeholder="e.g. scripts/extract.py or references/guide.md"
                        className="h-8 text-xs font-mono"
                        data-testid="skill-new-file-path-input"
                        required
                      />
                      <Textarea
                        value={newFileContent}
                        onChange={(e) => setNewFileContent(e.target.value)}
                        rows={6}
                        placeholder="File content..."
                        className="font-mono text-xs"
                        data-testid="skill-new-file-content-input"
                      />
                      <div className="flex justify-end gap-2">
                        <Button
                          type="button"
                          size="sm"
                          variant="outline"
                          onClick={() => setAddingFile(false)}
                        >
                          Cancel
                        </Button>
                        <Button
                          type="submit"
                          size="sm"
                          disabled={savingFile}
                          data-testid="skill-new-file-save-btn"
                        >
                          {savingFile ? "Saving..." : isCreating ? "Stage File" : "Save File"}
                        </Button>
                      </div>
                    </form>
                  ) : null}

                  {activeFilePath ? (
                    <div
                      className="rounded-lg border bg-muted/20 p-3 space-y-2"
                      data-testid="skill-file-editor"
                    >
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-xs font-mono font-medium truncate">
                          {activeFilePath}
                        </span>
                        <Button
                          type="button"
                          size="icon"
                          variant="ghost"
                          className="h-6 w-6"
                          onClick={() => setActiveFilePath(null)}
                          aria-label="Close file editor"
                        >
                          <X className="h-3.5 w-3.5" />
                        </Button>
                      </div>
                      {loadingFile ? (
                        <div className="py-4 flex items-center justify-center text-xs text-muted-foreground gap-2">
                          <Loader2 className="h-3.5 w-3.5 animate-spin" />
                          Loading file...
                        </div>
                      ) : (
                        <>
                          <Textarea
                            value={activeFileContent}
                            onChange={(e) => setActiveFileContent(e.target.value)}
                            rows={8}
                            className="font-mono text-xs"
                            data-testid="skill-file-content-editor"
                          />
                          <div className="flex justify-end gap-2">
                            <Button
                              type="button"
                              size="sm"
                              disabled={savingFile}
                              data-testid="skill-file-save-btn"
                              onClick={() => void handleSaveActiveFile()}
                            >
                              <Save className="h-3.5 w-3.5 mr-1" />
                              {savingFile ? "Saving..." : "Save File"}
                            </Button>
                          </div>
                        </>
                      )}
                    </div>
                  ) : null}
                </CardContent>
              </Card>
            </>
          )}
        </div>
      </div>

      {/* Delete Skill Confirmation Dialog */}
      <Dialog
        open={Boolean(confirmDeleteSkill)}
        onOpenChange={(nextOpen) => {
          if (!nextOpen && !deleting) {
            setConfirmDeleteSkill(null);
            setDeleteError(null);
          }
        }}
      >
        <DialogContent className="max-w-md" data-testid="delete-skill-dialog">
          <DialogHeader>
            <DialogTitle>Delete skill &ldquo;{confirmDeleteSkill?.name}&rdquo;?</DialogTitle>
            <DialogDescription>
              This permanently removes the skill from the platform library and deletes its copied
              files from all attached bots.
            </DialogDescription>
          </DialogHeader>
          {confirmDeleteSkill && confirmDeleteSkill.attached_bots.length > 0 ? (
            <div className="rounded-md border border-amber-500/40 bg-amber-500/10 p-2.5 text-xs space-y-1">
              <p className="font-medium flex items-center gap-1.5 text-amber-900 dark:text-amber-200">
                <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
                Will be removed from {confirmDeleteSkill.attached_bots.length} bot
                {confirmDeleteSkill.attached_bots.length === 1 ? "" : "s"}:
              </p>
              <p className="text-muted-foreground">
                {confirmDeleteSkill.attached_bots.map((b) => b.name).join(", ")}
              </p>
            </div>
          ) : null}
          {deleteError ? (
            <p className="text-xs text-destructive" role="alert">
              {deleteError}
            </p>
          ) : null}
          <div className="flex justify-end gap-2 pt-2">
            <Button
              type="button"
              variant="outline"
              disabled={deleting}
              onClick={() => {
                setConfirmDeleteSkill(null);
                setDeleteError(null);
              }}
            >
              Cancel
            </Button>
            <Button
              type="button"
              variant="destructive"
              disabled={deleting}
              data-testid="confirm-delete-skill-btn"
              onClick={() => void handleConfirmDeleteSkill()}
            >
              {deleting ? "Deleting..." : "Delete Skill"}
            </Button>
          </div>
        </DialogContent>
      </Dialog>
    </div>
  );
}
