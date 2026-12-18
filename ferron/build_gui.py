"""Desktop front end for the local Ferron build commands."""

import os
import platform
import queue
import signal
import subprocess
import sys
import threading
import time
import tkinter as tk
from tkinter import messagebox, ttk

ACTIONS = {
    "dev": (
        "Разработка",
        "Собрать",
        "Редактор, CLI и обновлятор в target/debug. Используется кэш Cargo.",
    ),
    "compact": (
        "Компактная",
        "Собрать",
        "Только редактор в target/ferron-compact/release. Отдельный кэш, без установщиков.",
    ),
    "mixed": (
        "Смешанная",
        "Собрать",
        "Оптимизация скорости для редактора, поиска и GPUI. Остальные компоненты оптимизированы по размеру.",
    ),
    "thin": (
        "ThinLTO",
        "Собрать",
        "Для замеров и подготовки релиза. Межмодульная оптимизация увеличивает время сборки.",
    ),
    "release": (
        "Релиз",
        "Собрать",
        "Оптимизированные бинарники в отдельном кэше релиза.",
    ),
    "package": (
        "Установщики",
        "Упаковать",
        "Сборка для текущей системы, лицензии и архив исходников.",
    ),
    "verify": (
        "Проверка",
        "Проверить",
        "Контрольные суммы последнего пакета и подпись, если она есть.",
    ),
    "sign": (
        "Подпись",
        "Подписать",
        "Подписать манифест обновления Ed25519 без публикации. Подпись ОС выполняется при упаковке.",
    ),
    "clean": (
        "Очистка кэша",
        "Очистить",
        "Удалить кэш релиза. Готовые пакеты, target/debug и глобальный кэш Cargo сохранятся.",
    ),
}
BG, PANEL, INK, MUTED, BLUE = "#1e1f22", "#2b2d30", "#e4e6eb", "#abb2bf", "#3574cf"


def collect(process, events):
    with process.stdout as stream:
        for line in stream:
            events.put(line)
    events.put(process.wait())


class Manager:
    def __init__(self, window, root, version, dist):
        self.window, self.root, self.dist = window, root, dist
        self.process = None
        self.events = queue.Queue()
        self.force = tk.BooleanVar(window)
        self.stopping = False
        window.title("Ferron  ·  Менеджер сборки")
        window.geometry("950x590")
        window.minsize(800, 490)
        window.configure(bg=BG)
        window.protocol("WM_DELETE_WINDOW", self.close)
        window.option_add("*Font", "TkDefaultFont")
        self.icon = tk.PhotoImage(file=str(root / "ferron/ferron.png"))
        window.iconphoto(True, self.icon)
        header = tk.Frame(window, bg=PANEL, padx=18, pady=14)
        header.pack(fill="x")
        self.label(header, "Ferron   /   Локальная сборка", bold=True).pack(side="left")
        self.label(
            header,
            f"{version}     ·     {platform.system()}  {platform.machine()}",
            MUTED,
        ).pack(side="right")
        sidebar = tk.Frame(window, bg=PANEL, padx=9, pady=12)
        sidebar.pack(side="left", fill="y", pady=(1, 0))
        self.buttons = {}
        for key, (title, _, _) in ACTIONS.items():
            button = self.button(sidebar, title, lambda name=key: self.select(name))
            button.configure(anchor="w", width=16)
            button.pack(fill="x", pady=2)
            self.buttons[key] = button
        content = tk.Frame(window, bg=BG, padx=20, pady=16)
        content.pack(fill="both", expand=True)
        self.title = self.label(content, "", bold=True)
        self.title.pack(anchor="w")
        self.detail = self.label(content, "", MUTED)
        self.detail.configure(wraplength=535, justify="left", height=2, anchor="w")
        self.detail.pack(fill="x", pady=5)
        toolbar = tk.Frame(content, bg=BG)
        toolbar.pack(fill="x")
        self.start = self.button(toolbar, "", self.run)
        self.start.configure(bg=BLUE, activebackground="#4682df")
        self.start.pack(side="left")
        self.stop = self.button(toolbar, "Остановить", self.cancel)
        self.stop.configure(state="disabled")
        self.stop.pack(side="left", padx=8)
        self.check = tk.Checkbutton(
            toolbar,
            text="Упаковать заново",
            variable=self.force,
            highlightthickness=0,
            bg=BG,
            fg=INK,
            selectcolor=PANEL,
            activebackground=BG,
            activeforeground=INK,
        )
        self.folder = self.button(toolbar, "Папка результата", self.open_folder)
        self.folder.pack(side="right")
        style = ttk.Style(window)
        style.theme_use("clam")
        style.configure(
            "Horizontal.TProgressbar",
            troughcolor=PANEL,
            background=BLUE,
            bordercolor=PANEL,
            lightcolor=BLUE,
            darkcolor=BLUE,
            thickness=3,
        )
        style.configure(
            "Vertical.TScrollbar",
            troughcolor=BG,
            background="#45484e",
            bordercolor=BG,
            arrowcolor=MUTED,
            lightcolor=BG,
            darkcolor=BG,
        )
        self.progress = ttk.Progressbar(content)
        self.progress.pack(fill="x", pady=(16, 10))
        self.status = self.label(content, "Готов к работе", MUTED)
        self.status.pack(anchor="w", pady=(0, 8))
        console = tk.Frame(content, bg=PANEL)
        console.pack(fill="both", expand=True)
        scroll = ttk.Scrollbar(console)
        scroll.pack(side="right", fill="y")
        self.log = tk.Text(
            console,
            bg="#15171a",
            fg="#ced4de",
            font="TkFixedFont",
            padx=12,
            pady=10,
            relief="flat",
            wrap="char",
            height=6,
            width=30,
            state="disabled",
            highlightthickness=0,
            yscrollcommand=scroll.set,
        )
        self.log.pack(fill="both", expand=True)
        scroll.configure(command=self.log.yview)
        self.select("compact")
        self.append(
            "Выберите операцию и нажмите кнопку запуска. Здесь появится вывод сборки.\n"
        )

    def label(self, parent, text, color=INK, bold=False):
        return tk.Label(
            parent,
            text=text,
            bg=parent["bg"],
            fg=color,
            font=("TkDefaultFont", 13, "bold") if bold else "TkDefaultFont",
        )

    def button(self, parent, text, command):
        return tk.Button(
            parent,
            text=text,
            command=command,
            bg=PANEL,
            fg=INK,
            activebackground="#414449",
            activeforeground=INK,
            disabledforeground="#878b93",
            relief="flat",
            borderwidth=0,
            padx=13,
            pady=8,
            highlightthickness=0,
            cursor="hand2",
        )

    def select(self, name):
        if self.process:
            return
        self.name = name
        title, action, detail = ACTIONS[name]
        for key, button in self.buttons.items():
            button.configure(bg="#2c4667" if key == name else PANEL)
        self.title.configure(text=title)
        self.detail.configure(text=detail)
        self.start.configure(text=action)
        self.check.pack_forget()
        if name == "package":
            self.check.pack(side="left")
        self.output = {
            "dev": self.root / "target/debug",
            "compact": self.root / "target/ferron-compact/release",
            "mixed": self.root / "target/ferron-mixed/release",
            "thin": self.root / "target/ferron-thin/release",
            "release": self.dist.parent / "cache/build/release",
            "clean": self.dist.parent,
        }.get(name, self.dist)
        self.folder.configure(state="normal" if self.output.is_dir() else "disabled")

    def open_folder(self):
        try:
            if os.name == "nt":
                os.startfile(self.output)
            else:
                subprocess.Popen(
                    ["open" if sys.platform == "darwin" else "xdg-open", self.output]
                )
        except OSError as error:
            messagebox.showerror("Папка результата", str(error))

    def append(self, text):
        follow = self.log.yview()[1] >= 0.999
        self.log.configure(state="normal")
        self.log.insert("end", text)
        if int(self.log.index("end").split(".")[0]) > 11000:
            self.log.delete("1.0", "1001.0")
        self.log.configure(state="disabled")
        if follow:
            self.log.see("end")

    def run(self):
        if self.process:
            return
        title, _, detail = ACTIONS[self.name]
        if self.name in ("clean", "sign") and not messagebox.askyesno(
            title, detail + "\n\nПродолжить?", default="no"
        ):
            return
        args = [self.name]
        if self.name == "package" and self.force.get():
            args.append("--force")
        try:
            self.process = subprocess.Popen(
                [sys.executable, "-u", "ferron/build.py", *args],
                cwd=self.root,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                stdin=subprocess.DEVNULL,
                text=True,
                errors="replace",
                start_new_session=os.name != "nt",
            )
        except OSError as error:
            messagebox.showerror(title, str(error))
            return
        self.append("\n$ ./ferron/build.sh " + " ".join(args) + "\n")
        self.started = time.monotonic()
        self.stopping = False
        for button in [*self.buttons.values(), self.start, self.check]:
            button.configure(state="disabled")
        self.stop.configure(
            state="normal" if self.name not in ("sign", "clean") else "disabled"
        )
        self.progress.configure(mode="indeterminate")
        self.progress.start()
        threading.Thread(
            target=collect, args=(self.process, self.events), daemon=True
        ).start()
        self.poll()

    def poll(self):
        elapsed = f"{time.monotonic() - self.started:.1f}"
        title = ACTIONS[self.name][0]
        self.status.configure(
            text=f"{title}   ·   {'Остановка' if self.stopping else 'Выполняется'}   ·   {elapsed} с",
            fg=MUTED,
        )
        lines = []
        for _ in range(300):
            try:
                event = self.events.get_nowait()
            except queue.Empty:
                break
            if isinstance(event, str):
                lines.append(event)
                continue
            self.process = None
            self.progress.stop()
            self.progress.configure(mode="determinate", value=100 if event == 0 else 0)
            for button in [*self.buttons.values(), self.start, self.check]:
                button.configure(state="normal")
            self.stop.configure(state="disabled")
            self.select(self.name)
            result = (
                "Готово"
                if event == 0
                else ("Остановлено" if self.stopping else f"Ошибка · код {event}")
            )
            self.status.configure(
                text=f"{title}   ·   {result}   ·   {elapsed} с",
                fg="#72c58e" if event == 0 else "#ff998c",
            )
            self.append("".join(lines))
            return
        if lines:
            self.append("".join(lines))
        self.window.after(80, self.poll)

    def cancel(self):
        if (
            not self.process
            or self.process.poll() is not None
            or self.name in ("sign", "clean")
        ):
            return
        try:
            if os.name == "nt":
                subprocess.run(
                    ["taskkill", "/PID", str(self.process.pid), "/T", "/F"], check=True
                )
            else:
                os.killpg(self.process.pid, signal.SIGTERM)
        except (OSError, subprocess.CalledProcessError) as error:
            messagebox.showerror("Остановка", str(error))
            return
        self.stopping = True
        self.stop.configure(state="disabled")

    def close(self):
        if self.process:
            messagebox.showinfo(
                "Операция выполняется",
                "Дождитесь завершения или остановите сборку перед закрытием окна.",
            )
        else:
            self.window.destroy()


def main(root, version, dist):
    try:
        window = tk.Tk()
    except tk.TclError as error:
        raise ValueError(f"Графический интерфейс недоступен. {error}") from error
    Manager(window, root, version, dist)
    window.mainloop()
