(() => {
    "use strict";
    const attributes = document.currentScript.dataset;
    const generation = Number(attributes.generation);
    const parentOrigin = attributes.parentOrigin;
    const send = payload => parent.postMessage({ ...payload, generation }, parentOrigin);
    const maxOffset = 16777216;
    const blocks = [...document.querySelectorAll("[data-preview-block]")];
    let pending = false;
    let ready = false;

    function transparent(block, opacity) {
        if (!block) return false;
        if (!opacity.has(block)) {
            opacity.set(block, Number(getComputedStyle(block).opacity) === 0
                || transparent(block.parentElement, opacity));
        }
        return opacity.get(block);
    }

    function visibleBlocks() {
        const opacity = new Map();
        const intersecting = new Map();
        for (const block of blocks) {
            const rect = block.getBoundingClientRect();
            if (rect.height > 0 && rect.width > 0 && rect.bottom > 0 && rect.top < innerHeight
                && rect.right > 0 && rect.left < innerWidth
                && getComputedStyle(block).visibility === "visible" && !transparent(block, opacity)) {
                intersecting.set(block, rect);
            }
        }
        const ancestors = new Set();
        for (const block of intersecting.keys()) {
            for (let ancestor = block.parentElement; ancestor; ancestor = ancestor.parentElement) {
                if (intersecting.has(ancestor)) ancestors.add(ancestor);
            }
        }
        return [...intersecting].find(([block]) => !ancestors.has(block));
    }

    function sample() {
        pending = false;
        const match = visibleBlocks();
        if (!match) return;
        const [block, rect] = match;
        const offset = Math.max(-maxOffset, Math.min(maxOffset, Math.round(rect.top)));
        send({ kind: "position", block: block.dataset.previewBlock, offset });
    }

    function scheduleSample() {
        if (ready && !pending) {
            pending = true;
            requestAnimationFrame(sample);
        }
    }

    function activate(event) {
        const link = event.target instanceof Element && event.target.closest("[data-preview-link]");
        if (!link || !event.isTrusted) return;
        if (!(event.type === "click" ? event.button === 0 : event.key === "Enter")) return;
        event.preventDefault();
        send({ kind: "activate", link: link.dataset.previewLink });
    }

    const slide = document.querySelector("body > .slide");
    function fitSlide() {
        if (!slide) return;
        slide.style.zoom = "1";
        const scale = Math.min(innerWidth / slide.offsetWidth, innerHeight / slide.offsetHeight);
        if (Number.isFinite(scale) && scale > 0) slide.style.zoom = String(scale);
    }

    document.addEventListener("click", activate);
    document.addEventListener("keydown", activate);
    addEventListener("scroll", scheduleSample, { passive: true });
    addEventListener("resize", () => {
        fitSlide();
        scheduleSample();
    });

    Promise.all([
        document.fonts.ready,
        ...[...document.images].map(image => image.decode().catch(() => {})),
    ]).then(() => requestAnimationFrame(() => {
        fitSlide();
        const target = attributes.anchor && document.getElementById(attributes.anchor);
        if (target) {
            target.scrollIntoView({ block: "start", behavior: "instant" });
        } else if (attributes.block) {
            const block = blocks.find(block => block.dataset.previewBlock === attributes.block);
            if (block) {
                const rect = block.getBoundingClientRect();
                const offset = Number(attributes.offset);
                const desired = offset <= -rect.height || offset >= innerHeight ? 0 : offset;
                scrollTo({ top: scrollY + rect.top - desired, behavior: "instant" });
            }
        }
        ready = true;
        scheduleSample();
    }));
})();
