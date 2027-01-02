// Opt-in check against the two native previews. No clipboard or CLI side effects.
const { test } = require('node:test');
const assert = require('node:assert/strict');
const { chromium } = require('playwright-core');

const previews = {
  zh: 'http://127.0.0.1:3000/pVisor/zh/',
  en: 'http://127.0.0.1:3001/pVisor/',
};

test('homepage controls in the rendered Zensical site', { timeout: 90000 }, async t => {
  const browser = await chromium.launch({
    channel: 'chrome',
    chromiumSandbox: true,
  });
  t.after(() => browser.close());
  for (const [locale, url] of Object.entries(previews)) {
    async function preview(t, options) {
      const page = await browser.newPage(options);
      t.after(() => page.close());
      page.setDefaultTimeout(5000);
      await page.route('**/*', route =>
        route.request().url().startsWith(url) ? route.continue() : route.abort());
      return page;
    }

    await t.test(`${locale} README demo link without JavaScript`, async t => {
      const page = await preview(t, { javaScriptEnabled: false });
      await page.goto(`${url}#staged-task-demo`);
      await page.locator('#staged-task-demo [data-fallback]').waitFor();
      assert.ok(await page.locator('.pv-demo-disclosure').evaluate(e => e.open));
    });

    for (const width of [1440, 390]) {
      await t.test(`${locale} at ${width}px`, async t => {
        const phone = width === 390;
        const height = phone ? 844 : 900;
        const page = await preview(t, {
          viewport: { width, height }, isMobile: phone, hasTouch: phone,
          reducedMotion: 'reduce',
        });
        const errors = [];
        page.on('pageerror', error => errors.push(error.message));
        await page.addInitScript(() => {
          document.execCommand = command => {
            if (command !== 'copy') return false;
            window.copied = getSelection().toString();
            return true;
          };
        });
        await page.goto(url);
        const demo = page.locator('[data-pv-demo]');
        const chapters = ['why-agents', 'workspace-versions', 'staged-task-demo', 'mechanisms', 'measurements', 'try-container'];
        const sections = page.locator(chapters.map(id => `#${id}`).join(', '));
        assert.deepEqual(await sections.evaluateAll(nodes => nodes.map(n => n.id)), chapters);
        assert.ok(await demo.isHidden());
        assert.ok(await page.locator('#workspace-versions a[href="reference/cli/#version-exec"]').isVisible());
        assert.ok(await page.locator('#workspace-versions a[href$="#check-selection"]:visible').count() > 0);
        assert.equal(await page.locator('#measurements').getByRole('table').count(), 2);

        const click = selector => phone ? page.tap(selector) : page.click(selector);
        await click('.pv-demo-disclosure > summary');
        await page.locator('[data-ready=true]').waitFor();
        assert.equal(await demo.getAttribute('data-playing'), 'false');
        assert.equal(await page.getByRole('slider', { name: locale === 'zh' ? '演示进度' : 'Playback' }).count(), 1);
        await click('.pv-demo-disclosure > summary');
        assert.ok(await demo.isHidden());

        await click('.pc-home-path summary');
        await click('.pc-home-brew summary');
        for (const id of ['install-path', 'install-pip', 'install-brew', 'pc-home-docker-example', 'pc-home-session-example']) {
          if (id === 'pc-home-session-example') await click('label[for=pc-home-session]');
          const code = page.locator(`#${id} pre code`);
          await page.evaluate(() => { window.copied = null; });
          await click(`#${id} [data-clipboard-target]`);
          assert.equal(await page.evaluate(() => window.copied), await code.textContent(), id);
          assert.ok(await code.evaluate(e => e.scrollWidth <= e.clientWidth + 1), id);
        }

        await click('nav a[href="#staged-task-demo"]');
        await demo.waitFor();
        assert.ok(await page.locator('#staged-task-demo').evaluate(e => {
          const rect = e.getBoundingClientRect();
          return rect.top >= 0 && rect.top < innerHeight;
        }));
        await click('[data-chapter="2"]');
        const tag = page.locator('.pv-history-tag[data-pick=price]');
        await tag.focus();
        for (const key of ['Enter', 'Space']) {
          await page.keyboard.press(key);
          assert.ok(await tag.evaluate(e => document.activeElement === e));
        }
        const task = '.pv-sim-session[data-pick=price]';
        await page.locator(task).evaluate(e => e.scrollIntoView({ block: 'end', behavior: 'instant' }));
        await click(task);
        if (phone) {
          const note = page.locator('.pv-selection');
          const box = await note.boundingBox();
          assert.ok(box.y >= 48 && box.y + box.height <= height);
          assert.ok((await note.textContent()).includes(await page.locator('.pv-conflict-note').textContent()));
          await click('.pv-selection a');
        }
        const file = page.locator('[data-file]');
        await click('[data-action=play]');
        await file.focus();
        assert.equal(await demo.getAttribute('data-playing'), 'false');
        await file.selectOption('tests/test_pricing.py');
        assert.ok(await file.evaluate(e => document.activeElement === e));
        assert.match(await page.locator('[data-diff]').textContent(), /test_decimal_total/);
        if (phone) {
          await click('.pv-back-to-playback');
          assert.ok(await page.locator('#pv-time-range').evaluate(e => document.activeElement === e));
          assert.equal(await demo.getAttribute('data-playing'), 'false');
        }
        await click('[data-chapter="5"]');
        assert.match(await page.locator('[data-project]').textContent(), /20\/20/);
        assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
        assert.deepEqual(errors, []);
      });
    }
  }
});
