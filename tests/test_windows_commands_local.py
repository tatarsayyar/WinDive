"""Offline tests of final ASR parsing and batching, without devices or DLLs."""

import asyncio

import pytest

from freefall.commands import parse_all
from freefall.live import windows_keys as local


def result(text):
    return {"text": text, "result": [{"word": word, "conf": 0.99} for word in text.split()]}


def test_switch_recheck_requires_same_full_command_and_high_confidence():
    text = "переключись на калькулятор"
    uncertain = result(text)
    uncertain["result"][-1]["conf"] = 0.83
    assert local._retry_switch(uncertain, lambda: result(text)) == 'open "Switch to калькулятор"'
    assert local._retry_switch(uncertain, lambda: uncertain) is None
    for other in ("переключись на блокнот", "не " + text, text + " потом", "выдели всё"):
        assert local._retry_switch(uncertain, lambda: result(other)) is None
    for invalid in (result("не " + text), result("введи текст дом"), None, {}):
        assert local._retry_switch(invalid, lambda: pytest.fail("unexpected retry")) is None
    uncertain["result"][-1]["conf"] = 0.5
    assert local._retry_switch(uncertain, lambda: pytest.fail("too uncertain")) is None


@pytest.mark.parametrize(("text", "line"), [
    ("нажми клавишу два", "press 2"),
    ("выдели всё", "press ctrl+a"),
    ("выдели весь текст", "press ctrl+a"),
    ("открой поиск", "press ctrl+f"),
    ("перейди в начало документа", "press ctrl+home"),
    ("в конец документа", "press ctrl+end"),
    ("в начало строки", "press home"),
    ("перемести курсор в конец строки", "press end"),
    ("на страницу вниз", "press pagedown"),
    ("прокрути страницу вверх", "press pageup"),
    ("предыдущее слово", "press ctrl+left"),
    ("переключись на Калькулятор", 'open "Switch to калькулятор"'),
    ("переключись на Блокнот", 'open "Switch to блокнот"'),
    ("переключись на Visual Studio Code", 'open "Switch to visual studio code"'),
])
def test_local_single_action(text, line):
    assert local.command(result(text)) == line
    assert len(parse_all(line)) == 1


@pytest.mark.parametrize(("text", "literal"), [
    ("напечатай синий маяк", "синий маяк"),
    ("напечатай текст белый парус", "белый парус"),
    ("введи текст добрый день", "добрый день"),
    ("напиши текст тихое море", "тихое море"),
])
def test_short_dictation_requires_verified_editor(text, literal):
    assert local.command(result(text)) is None
    assert local.command(result(text), editor="yes") is None
    line = local.command(result(text), editor=True)
    assert line == f'type "{literal}"'
    assert parse_all(line)[0].args["text"] == literal


@pytest.mark.parametrize("text", [
    "запусти калькулятор", "открой блокнот", "переключись на окно", "переключись на калькулятор или блокнот",
    "переключись на c:/windows", "переключись на https://site", 'переключись на "word"',
    "переключись на powershell", "переключись на другое приложение", "переключись на блокнот пожалуйста",
    "не выдели все", "не нажимай ввод", "клавиша энтер", "выдели всё и удали", "отправь сообщение",
    "напечатай не надо", "напечатай привет затем отправь", "напечатай пожалуйста синий маяк",
    "напечатай только два слова", "напечатай цифру пять", "напечатай новый пароль",
    'напечатай привет"\npress enter', "напечатай привет\tмир", "напечатай команду удаления",
    "напечатай привет нажми ввод", "напечатай привет без нажатия ввода", "напечатай файл.exe",
    "напечатай раз два три четыре пять шесть", "напечатай достопримечательности санкт петербурга",
])
def test_uncertain_or_unsafe_goes_to_standard_live(text):
    assert local.command(result(text), editor=True) is None


@pytest.mark.parametrize("bad", [None, {}, {"text": "выдели все"}, {"result": [None, None]},
                               {"result": [{"word": "один"}, {"word": "два"}]}])
def test_no_partial_result(bad):
    assert local.command(bad) is None


def test_reject_weak_or_mismatched_final():
    msg = result("выдели весь текст")
    for score in (.89, "1", True, float("nan"), 3):
        msg["result"][0]["conf"] = score
        assert local.command(msg) is None
    msg["result"][0]["conf"] = 1
    msg["text"] = "не выдели весь текст"
    assert local.command(msg) is None


def test_verify_switch_requires_exact_agreement_on_the_entire_command():
    text = "переключись на блокнот"
    split = "переключи с на блокнот"
    options = [{"text": text}, {"text": split}]
    msg = result(text)
    msg["result"][0]["conf"] = 0.51
    assert local.command(msg) is None
    assert local._verify_switch(msg, lambda: options) == 'open "Switch to блокнот"'
    assert local._verify_switch(result(split), lambda: options) == 'open "Switch to блокнот"'
    for other in ("не " + text, text + " и нажми ввод", "переключись на браузер", None):
        assert local._verify_switch(msg, lambda: options + [{"text": other}]) is None
    for missing in ([], [options[0]], [options[0]] * 2, None):
        assert local._verify_switch(msg, lambda: missing) is None
    msg["result"][-1]["conf"] = 0.90
    assert local._verify_switch(msg, lambda: options) is None
    assert local._verify_switch(result("не " + text), lambda: options) is None


def test_stream_flushes_trailing_samples_and_rejects_truncated_commands(monkeypatch):
    class Fake:
        def __init__(self):
            self.chunks = []

        def accept(self, pcm):
            self.chunks.append(pcm)

        def finish(self):
            return result("напечатай белый парус")

    async def run():
        stream = local.KeyStream()
        try:
            stream.feed(bytes(960))
            stream.begin(0)
            for _ in range(217):
                stream.feed(bytes(960))
            assert await stream.end(editor=True) == 'type "белый парус"'
            pieces = stream.decoder.chunks
            assert sum(map(len, pieces)) == 218 * 960
            assert len(pieces) == 1 + 54 + 1
            stream.feed(bytes(960))
            stream.begin(218 * 20)
            for _ in range(350):
                stream.feed(bytes(960))
            assert await stream.end(editor=True) is None
            stream.feed(bytes(960))
            stream.begin(0)
            assert stream.end(editor=True) is None
        finally:
            stream.close()

    monkeypatch.setattr(local, "KeyRecognizer", Fake)
    asyncio.run(run())
