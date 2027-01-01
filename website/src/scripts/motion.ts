/**
 * BarePDF Website — Lightweight Motion & Micro-interaction Module
 * Aesthetic: "Archival Proof Sheet" — taut, instant, decisive.
 * Zero external dependencies. Bundled by Astro under script-src 'self'.
 */

const REVEAL_SELECTOR = '[data-reveal]';
const HERO_SECTION_SELECTOR = '[data-section="hero"], [data-section$="-hero"]';
const COPY_SELECTOR = '[data-copy-target]';

// Decaying sibling stagger (~40ms step, capped so long groups never drag)
const STAGGER_STEPS_MS = [0, 40, 76, 108, 136, 160];

function isHeroOrAboveFold(el: HTMLElement): boolean {
  if (el.closest(HERO_SECTION_SELECTOR)) {
    return true;
  }
  const rect = el.getBoundingClientRect();
  return rect.top < window.innerHeight * 0.92;
}

function revealElement(el: HTMLElement, delayMs: number): void {
  if (el.dataset.revealState === 'visible') return;
  if (delayMs > 0) {
    el.style.transitionDelay = `${delayMs}ms`;
  }
  el.dataset.revealState = 'visible';

  // Clear inline delay after the transition settles so future hover/focus states stay instant.
  const clearDelay = () => {
    el.style.transitionDelay = '';
    el.removeEventListener('transitionend', clearDelay);
  };
  el.addEventListener('transitionend', clearDelay, { once: true });
  window.setTimeout(clearDelay, delayMs + 420);
}

function initScrollReveals(reduceMotionQuery: MediaQueryList): void {
  const targets = Array.from(document.querySelectorAll<HTMLElement>(REVEAL_SELECTOR));
  if (targets.length === 0) return;

  const markAllVisible = () => {
    for (const el of targets) {
      el.style.transitionDelay = '';
      el.dataset.revealState = 'visible';
    }
  };

  if (reduceMotionQuery.matches || typeof IntersectionObserver === 'undefined') {
    markAllVisible();
    return;
  }

  const pending: HTMLElement[] = [];
  for (const el of targets) {
    if (isHeroOrAboveFold(el)) {
      el.dataset.revealState = 'visible';
    } else {
      el.dataset.revealState = 'pending';
      pending.push(el);
    }
  }

  // Only opt into hidden-before-reveal styling once JS has safely triaged hero elements.
  document.documentElement.classList.add('motion-ready');

  if (pending.length === 0) return;

  const observer = new IntersectionObserver(
    (entries) => {
      const entering = entries
        .filter((entry) => entry.isIntersecting)
        .map((entry) => entry.target as HTMLElement);

      if (entering.length === 0) return;

      // Group siblings by parent so sibling cards/rows settle in a single wave.
      const parentCounts = new Map<Element | null, number>();
      for (const el of entering) {
        const idx = parentCounts.get(el.parentElement) ?? 0;
        const delay = STAGGER_STEPS_MS[Math.min(idx, STAGGER_STEPS_MS.length - 1)];
        parentCounts.set(el.parentElement, idx + 1);
        revealElement(el, delay);
        observer.unobserve(el);
      }
    },
    {
      threshold: 0.08,
      rootMargin: '0px 0px -36px 0px',
    }
  );

  for (const el of pending) {
    observer.observe(el);
  }

  reduceMotionQuery.addEventListener('change', (event) => {
    if (event.matches) {
      observer.disconnect();
      document.documentElement.classList.remove('motion-ready');
      markAllVisible();
    }
  });
}

function initScrollProgress(reduceMotionQuery: MediaQueryList): void {
  const header = document.querySelector<HTMLElement>('header.header');
  if (!header || header.querySelector('.scroll-progress')) return;

  const bar = document.createElement('div');
  bar.className = 'scroll-progress';
  bar.setAttribute('aria-hidden', 'true');
  header.appendChild(bar);

  let rafId = 0;

  const update = () => {
    rafId = 0;
    const maxScroll = document.documentElement.scrollHeight - window.innerHeight;
    const progress = maxScroll > 0 ? Math.min(1, Math.max(0, window.scrollY / maxScroll)) : 0;
    bar.style.transform = `scaleX(${progress.toFixed(4)})`;
  };

  const scheduleUpdate = () => {
    if (rafId !== 0) return;
    rafId = window.requestAnimationFrame(update);
  };

  update();

  if (reduceMotionQuery.matches) {
    bar.style.display = 'none';
  }

  window.addEventListener('scroll', scheduleUpdate, { passive: true });
  window.addEventListener('resize', scheduleUpdate, { passive: true });

  reduceMotionQuery.addEventListener('change', (event) => {
    bar.style.display = event.matches ? 'none' : '';
    if (!event.matches) scheduleUpdate();
  });
}

function initCopyFeedback(): void {
  const timers = new WeakMap<HTMLElement, number>();

  document.addEventListener('click', (event) => {
    const target = event.target;
    if (!(target instanceof Element)) return;

    const btn = target.closest<HTMLElement>(COPY_SELECTOR);
    if (!btn) return;

    const prevTimer = timers.get(btn);
    if (prevTimer !== undefined) {
      window.clearTimeout(prevTimer);
    }

    btn.dataset.copied = 'true';
    const nextTimer = window.setTimeout(() => {
      delete btn.dataset.copied;
      timers.delete(btn);
    }, 1800);
    timers.set(btn, nextTimer);
  });
}

function initMotion(): void {
  const reduceMotionQuery = window.matchMedia('(prefers-reduced-motion: reduce)');
  initScrollReveals(reduceMotionQuery);
  initScrollProgress(reduceMotionQuery);
  initCopyFeedback();
}

if (document.readyState === 'loading') {
  document.addEventListener('DOMContentLoaded', initMotion, { once: true });
} else {
  initMotion();
}
