const descriptions = {
  editor: ['Проект aurora и функция sunrise на Rust в редакторе Ferron', 'Откройте проект и запускайте тесты прямо из редактора.'],
  map: ['Окно структуры проекта с модулями Go, Node.js и Python', 'Проверьте версии инструментов и конфликты настроек по модулям.'],
  dependencies: ['Зависимости модулей Cargo в дереве проекта и панели сборки', 'Проследите путь от модуля проекта до транзитивной зависимости.'],
  preview: ['Сравнение двух файлов перед исправлением замечаний', 'Выберите правки в каждом файле перед применением.']
};
const screenButton = document.querySelector('.screen');
const preview = screenButton.querySelector('img');
const caption = document.querySelector('figcaption');
const dialog = document.querySelector('dialog');
const views = document.querySelectorAll('[data-view]');
for (const button of views) {
  button.onclick = () => {
    const key = button.dataset.view;
    for (const view of views) view.setAttribute('aria-pressed', String(view === button));
    preview.src = key + '.webp';
    [preview.alt, caption.textContent] = descriptions[key];
  };
}
screenButton.onclick = () => {
  const full = dialog.querySelector('img');
  full.src = preview.src;
  full.alt = preview.alt;
  dialog.showModal();
  dialog.querySelector("div").scrollTo(0, 0);
};
dialog.onclick = event => {
  if (event.target === dialog || event.target.tagName === "BUTTON") dialog.close();
};
const copy = document.querySelector('#copy');
const code = document.querySelector('code');
copy.onclick = async () => {
  try {
    await navigator.clipboard.writeText(code.textContent);
    copy.textContent = 'Скопировано';
  } catch {
    window.getSelection().selectAllChildren(code);
    copy.textContent = 'Текст выделен. Нажмите Ctrl+C или ⌘C';
  }
};
