function AssistantComposer() {
  return (
    <section className="assistant-area" aria-label="Filemind assistant">
      <form className="assistant-composer" onSubmit={(event) => event.preventDefault()}>
        <div className="assistant-composer__field">
          <label className="visually-hidden" htmlFor="assistant-prompt">Ask Filemind</label>
          <textarea
            id="assistant-prompt"
            rows={2}
            disabled
            placeholder="Ask about your files or give an instruction..."
            aria-describedby="assistant-status attachment-help"
          />
        </div>
        <div className="assistant-composer__actions">
          <span id="attachment-help" className="visually-hidden">Attachments are unavailable in this build.</span>
          <button className="composer-action" type="button" disabled aria-label="Attachments unavailable" title="Attachments unavailable">
            <svg viewBox="0 0 20 20" aria-hidden="true">
              <path d="m7.5 10.8 4.6-4.6a2.1 2.1 0 0 1 3 3l-6.6 6.6a3.5 3.5 0 0 1-5-5l6.6-6.6" />
            </svg>
          </button>
          <button className="composer-send" type="submit" disabled aria-label="Send command unavailable">
            <svg viewBox="0 0 20 20" aria-hidden="true">
              <path d="M10 15V5m0 0L6 9m4-4 4 4" />
            </svg>
          </button>
        </div>
      </form>
      <p id="assistant-status" className="assistant-status">AI commands are unavailable in this build.</p>
    </section>
  );
}

export default AssistantComposer;
