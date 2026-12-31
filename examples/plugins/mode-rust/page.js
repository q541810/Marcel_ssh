// 本页实例独享勾选状态。关闭页面即丢弃，初始值相当于 rw-r--r--。
let mode = 0o644;

globalThis.render = function render({ html, event, output }) {
  const preset = /^preset-([0-7]{3})$/.exec(event);
  const bit = /^bit-([0-8])$/.exec(event);
  if (preset) mode = parseInt(preset[1], 8);
  if (bit) mode ^= 1 << Number(bit[1]);

  const digits = mode.toString(8).padStart(3, '0');
  const presets = ['600', '644', '755'].map(value =>
    '<button data-event="preset-' + value + '" aria-pressed="' + (digits === value) + '">' + value + '</button>'
  ).join('');
  let symbols = '';
  let rows = '';
  ['所有者', '用户组', '其他人'].forEach((owner, i) => {
    rows += '<strong>' + owner + '</strong>';
    ['读取', '写入', '执行'].forEach((name, j) => {
      const shift = 8 - i * 3 - j;
      const active = Boolean(mode & (1 << shift));
      const symbol = active ? 'rwx'[j] : '-';
      symbols += symbol;
      rows += '<button data-event="bit-' + shift + '" aria-label="' + owner + name +
        '" aria-pressed="' + active + '">' + symbol + '</button>';
    });
  });

  // 只在当前选择与结果对应时展示文本。插件输出交给宿主作为纯文本填入。
  const details = output && output.startsWith(digits + ' · ') ? '<output></output>' : '';
  return html.replaceAll('{{mode}}', digits)
    .replace('{{symbols}}', symbols)
    .replace('{{presets}}', presets)
    .replace('{{rows}}', rows)
    .replace('{{details}}', details);
};
