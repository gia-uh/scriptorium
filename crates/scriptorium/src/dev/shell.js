(() => {
    "use strict";
    let running = false;

    function authorize() {
        const capability = location.hash.slice(1);
        history.replaceState(null, "", "/");
        if (!/^[0-9a-f]{64}$/.test(capability) || running) return;
        running = true;

        const listeners = new AbortController();
        const listenerOptions = { signal: listeners.signal };
        const get = id => document.getElementById(id);
        const unit = get("unit");
        const edition = get("edition");
        const view = get("view");
        const preview = get("preview");
        const button = get("export");
        const result = get("result");
        const status = get("status");
        let state;
        let frame;
        let shown;
        let pdfUrl;
        let shownPdf;
        let generation = 0;
        let exporting = false;
        let selectedEdition;
        let shownKey;
        let previewRequest;
        let position;
        let selection;

        function request(path, payload, signal) {
            const headers = { Authorization: "Bearer " + capability };
            const options = { headers, signal, cache: "no-store", credentials: "omit", redirect: "error" };
            if (payload) {
                options.method = "POST";
                headers["Content-Type"] = "application/json";
                options.body = JSON.stringify(payload);
            }
            return fetch(path, options);
        }

        function options(control, choices, selected) {
            control.replaceChildren(...choices.map(choice => new Option(choice.title, choice.id)));
            control.disabled = !choices.length;
            control.value = selected ?? "";
        }

        function setError(message) {
            get("errors").hidden = !message;
            get("errors").textContent = message || "";
        }

        function clearFrame() {
            shown = undefined;
            frame = undefined;
            preview.replaceChildren();
            if (pdfUrl) URL.revokeObjectURL(pdfUrl);
            pdfUrl = undefined;
            shownPdf = undefined;
        }

        function escape(value) {
            return String(value ?? "").replaceAll("&", "&amp;").replaceAll('"', "&quot;")
                .replaceAll("<", "&lt;").replaceAll(">", "&gt;");
        }

        async function fetchFrameAssets(data, revision, signal) {
            const entries = await Promise.all(data.assets.map(async id => {
                if (!/^[a-f0-9]{32}-[0-9]+$/.test(id)) throw new Error("Invalid preview asset");
                const response = await request(`/assets/${revision}/${id}`, undefined, signal);
                if (!response.ok) throw new Error("Preview asset is unavailable");
                const blob = await response.blob();
                const url = await new Promise((resolve, reject) => {
                    signal.throwIfAborted();
                    const reader = new FileReader();
                    const abort = () => {
                        reject(signal.reason);
                        reader.abort();
                    };
                    signal.addEventListener("abort", abort, { once: true });
                    reader.addEventListener("load", () => resolve(reader.result), { once: true });
                    reader.addEventListener("error", () => reject(reader.error), { once: true });
                    reader.addEventListener("loadend", () => signal.removeEventListener("abort", abort), { once: true });
                    reader.readAsDataURL(blob);
                });
                return [`data:,scriptorium-${id}.`, url];
            }));
            for (const [marker, url] of entries) data.html = data.html.replaceAll(marker, () => url);
        }

        function localFrame(data, restore, anchor, currentGeneration) {
            const child = document.createElement("iframe");
            child.title = "Web preview";
            child.setAttribute("sandbox", "allow-scripts");
            const metadata = {
                "parent-origin": location.origin,
                generation: currentGeneration,
                block: restore?.block,
                offset: restore?.offset,
                anchor,
            };
            const attributes = Object.entries(metadata)
                .map(([key, value]) => ` data-${key}="${escape(value)}"`).join("");
            child.srcdoc = `<!doctype html><meta http-equiv="Content-Security-Policy" content="${escape(data.policy)}">`
                + data.html + `<script${attributes}>${data.reporter}<\/script>`;
            return child;
        }

        function validMessage(data, fields) {
            return data && typeof data === "object" && Object.keys(data).length === fields.length
                && fields.every(field => Object.hasOwn(data, field));
        }

        addEventListener("message", event => {
            if (!frame || event.source !== frame.contentWindow || event.origin !== "null" || !shown) return;
            const data = event.data;
            if (data?.generation !== shown.generation) return;
            if (data.kind === "position" && validMessage(data, ["kind", "generation", "block", "offset"])
                && typeof data.block === "string" && shown.blocks.includes(data.block)
                && Number.isInteger(data.offset) && Math.abs(data.offset) <= 16777216) {
                position = { unit: shown.unit, block: data.block, offset: data.offset };
            }
            if (data.kind === "activate" && validMessage(data, ["kind", "generation", "link"])
                && typeof data.link === "string" && shown.revision === state.revision
                && Object.hasOwn(shown.links, data.link)) {
                const target = shown.links[data.link];
                selectUnit(target.unit, target.anchor);
            }
        }, listenerOptions);

        function closest(oldItems, newItems, oldId) {
            const index = oldItems.indexOf(oldId);
            if (index < 0) return undefined;
            const available = new Set(newItems);
            for (let distance = 1; distance < oldItems.length; distance++) {
                for (const neighbor of [oldItems[index - distance], oldItems[index + distance]]) {
                    if (available.has(neighbor)) return neighbor;
                }
            }
            return undefined;
        }

        function selectUnit(id, anchor) {
            if (!state?.display?.units.some(item => item.id === id)) return;
            unit.value = id;
            selection = id;
            position = undefined;
            notifySelection();
            refreshFrame(anchor, true).catch(error => setError(error.message));
        }

        async function refreshFrame(anchor, explicit = false) {
            const current = state?.display;
            const selected = current?.units.find(item => item.id === unit.value);
            const selectedView = view.value;
            if (selectedView === "web" && current?.revision !== state?.revision) {
                if (previewRequest) {
                    ++generation;
                    previewRequest.abort();
                    previewRequest = undefined;
                    shownKey = undefined;
                }
                return;
            }
            const key = JSON.stringify([
                current?.revision, selected?.id, selectedView,
                selectedView === "web" ? undefined : edition.value,
            ]);
            if (shownKey === key && !explicit) return;
            const next = ++generation;
            previewRequest?.abort();
            previewRequest = undefined;
            shownKey = key;
            if (!selected) {
                clearFrame();
                return;
            }
            if (view.value === "web") {
                const controller = new AbortController();
                previewRequest = controller;
                const signal = AbortSignal.any([controller.signal, listeners.signal, AbortSignal.timeout(6000)]);
                try {
                    const response = await request(`/unit/${current.revision}/${selected.id}`, undefined, signal);
                    if (!response.ok) throw new Error("Web preview is unavailable");
                    const data = await response.json();
                    if (next !== generation) return;
                    await fetchFrameAssets(data, current.revision, signal);
                    if (next !== generation) return;
                    const restore = !explicit && position?.unit === selected.id ? position : undefined;
                    const replacement = localFrame(data, restore, anchor, next);
                    replacement.dataset.revision = String(current.revision);
                    clearFrame();
                    shown = {
                        generation: next, revision: current.revision, unit: selected.id,
                        blocks: data.blocks, links: data.links,
                    };
                    frame = replacement;
                    preview.replaceChildren(frame);
                } catch (error) {
                    if (next === generation) {
                        shownKey = undefined;
                        setError(error.message);
                    }
                } finally {
                    if (previewRequest === controller) previewRequest = undefined;
                }
                return;
            }
            if (shownPdf?.view !== selectedView) clearFrame();
            let pdfRevision = current.revision;
            let pdfEdition = edition.value;
            const path = () => `/${selectedView}/${pdfRevision}/${encodeURIComponent(pdfEdition)}/${selected.id}`;
            let response = await request(path());
            if (!response.ok && next === generation) {
                shownKey = undefined;
                if (shownPdf || selectedView !== "book" || !state.previousBook) return;
                pdfRevision = state.previousBook.revision;
                pdfEdition = state.previousBook.edition;
                response = await request(path());
            }
            if (!response.ok || next !== generation) return;
            const blob = await response.blob();
            if (next !== generation) return;
            clearFrame();
            pdfUrl = URL.createObjectURL(blob);
            shownPdf = { view: selectedView, revision: pdfRevision, edition: pdfEdition };
            const pdf = document.createElement("iframe");
            pdf.title = selectedView === "chapter" ? "Provisional chapter PDF" : "Book PDF";
            pdf.dataset.revision = String(pdfRevision);
            pdf.dataset.edition = pdfEdition;
            pdf.src = pdfUrl;
            preview.replaceChildren(pdf);
        }

        function filename(key, revision) {
            const safe = [...new TextEncoder().encode(key)].map(byte => {
                const char = String.fromCharCode(byte);
                return /^[a-z0-9_-]$/.test(char) ? char : "%" + byte.toString(16).toUpperCase().padStart(2, "0");
            }).join("");
            return `scriptorium-${safe}-r${revision}.pdf`;
        }

        button.addEventListener("click", async () => {
            if (button.disabled || exporting) return;
            const revision = state.revision;
            const key = edition.value;
            exporting = true;
            button.disabled = true;
            result.textContent = `Exporting ${key} · r${revision}`;
            try {
                const response = await request("/export", { revision, edition: key });
                if (!response.ok) throw new Error(await response.text());
                const url = URL.createObjectURL(await response.blob());
                const link = document.createElement("a");
                link.href = url;
                link.download = filename(key, revision);
                document.body.append(link);
                link.click();
                link.remove();
                setTimeout(() => URL.revokeObjectURL(url), 1000);
                result.textContent = `Downloaded ${key} · r${revision}`;
            } catch (error) {
                result.textContent = error.message;
            } finally {
                exporting = false;
                button.disabled = !state?.exportable;
            }
        }, listenerOptions);

        function notifySelection() {
            if (state && edition.value && unit.value !== "") {
                request("/selection", {
                    revision: state.revision, edition: edition.value, unit: Number(unit.value),
                }).catch(() => {});
            }
        }

        unit.addEventListener("change", () => selectUnit(unit.value), listenerOptions);
        edition.addEventListener("change", () => {
            selectedEdition = edition.value;
            notifySelection();
            refreshFrame().catch(error => setError(error.message));
        }, listenerOptions);
        view.addEventListener("change", () => {
            if (view.value !== "web") notifySelection();
            refreshFrame().catch(error => setError(error.message));
        }, listenerOptions);

        function update(next) {
            const old = state?.display?.units ?? [];
            state = next;
            const units = state.display?.units ?? [];
            const ids = units.map(item => item.id);
            if (!ids.includes(selection)) {
                selection = closest(old.map(item => item.id), ids, selection) ?? ids[0];
                position = undefined;
            }
            const selected = units.find(item => item.id === selection);
            if (position && selected && !selected.blocks.includes(position.block)) {
                const previous = old.find(item => item.id === selected.id);
                const replacement = closest(previous?.blocks ?? [], selected.blocks, position.block)
                    ?? selected.blocks[0];
                position = replacement ? { unit: selection, block: replacement, offset: 0 } : undefined;
            }
            const editions = state.editions.map(id => ({ id, title: id }));
            if (!state.editions.includes(selectedEdition)) selectedEdition = state.editions[0];
            options(unit, units, selection);
            options(edition, editions, selectedEdition);
            button.disabled = exporting || !state.exportable || !selectedEdition;
            get("ambient").hidden = !state.live;
            const label = view.value === "web" ? "Web · document"
                : `${view.value === "chapter" ? "Chapter PDF · provisional" : "Book PDF"} · ${edition.value}`;
            const previewRevision = view.value === "web" && shown ? shown.revision : state.display?.revision;
            const previous = previewRevision !== undefined && previewRevision !== state.revision
                ? ` · previous preview r${previewRevision}` : "";
            const previousPdf = shownPdf && (
                shownPdf.revision !== state.revision || shownPdf.edition !== edition.value
            ) ? ` · previous PDF ${shownPdf.edition} r${shownPdf.revision}` : "";
            status.dataset.observedAtMs = state.observedAtMs;
            status.textContent = `${label} · r${state.revision} · ${state.phase}${previous}${previousPdf}`;
            const printError = view.value === "chapter" ? state.chapterError
                : view.value === "book" ? state.printError : undefined;
            setError([state.error, printError].filter(Boolean).join("\n"));
            refreshFrame().catch(error => setError(error.message));
        }

        async function refresh() {
            try {
                const response = await request("/state");
                if (response.status === 403) {
                    clearFrame();
                    running = false;
                    listeners.abort();
                    get("reopen").hidden = false;
                    get("session").hidden = true;
                    return;
                }
                if (!response.ok) throw new Error("Development session is unavailable");
                update(await response.json());
            } catch (error) {
                setError(error.message);
            }
            setTimeout(refresh, 90);
        }

        get("reopen").hidden = true;
        get("session").hidden = false;
        status.textContent = "Web · document · Building";
        refresh();
    }

    addEventListener("hashchange", authorize);
    authorize();
})();
