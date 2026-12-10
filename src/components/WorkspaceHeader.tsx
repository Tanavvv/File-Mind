function WorkspaceHeader({ title }: { title: string }) {
  return (
    <section className="workspace-header" aria-labelledby="workspace-title">
      <div>
        <p className="eyebrow">FILEMIND / WORKSPACE</p>
        <h1 id="workspace-title">{title}</h1>
      </div>
    </section>
  );
}

export default WorkspaceHeader;
