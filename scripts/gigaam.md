# GigaAM v4 для WinDive

Дополнительный пакет для Windows x64 использует CPU и встроенный Python 3.13.
GigaAM получает монофонический звук PCM16 с частотой 24 кГц. WinDive преобразует
его в 16 кГц. Потоковая модель v4_ctc обрабатывает блоки с контекстом 160 мс
и возвращает текст без пунктуации. Это размер блока распознавания. Время до
действия в приложении зависит также от детектора конца речи и обработки команды.
Показатель conf — геометрическое среднее вероятностей символов CTC в слове.
Вероятность правильности всей команды по нему оценивать нельзя.

Распознавание внутри модуля выполняется локально. Включение этого модуля
само по себе не отключает другие сетевые возможности Live. Модель занимает
около 1 ГБ на диске. Для установки нужно свободное место для ZIP и распаковки.

## Установка и проверка для разработчика

Сохраните файл WinDive-GigaAM-v4-x64.zip из соответствующего выпуска.
Откройте PowerShell в папке с архивом. Эти команды не открывают микрофон.

```powershell
$py = "$env:ProgramFiles\WinDive\brain\python\python.exe"
& $py -I -B -m freefall.live.gigaam install .\WinDive-GigaAM-v4-x64.zip
& $py -I -B -m freefall.live.gigaam check
```

Код возврата 0 означает готовность. Код 2 при проверке означает отсутствие
пакета или неподходящий манифест. Код 1 означает ошибку. При установке
проверяется контрольная сумма архива из дистрибутива. Перед первым импортом
проверяются манифест и хеши всех файлов. Данные находятся в профиле
%LOCALAPPDATA%\Freefall\Models\gigaam-v4. Не добавляйте другие файлы в эту папку.

Для прогона на собственном тестовом WAV используйте PCM16 24 кГц, один канал.
Скрипт печатает распознанный текст в терминал. Он не выполняет команды.

```powershell
& $py -I -B -X utf8 scripts/gigaam_probe.py sample.wav --repeat 3
```

## Сборка дополнительного архива

Используйте отдельную чистую папку Windows x64, Python 3.13, Git и uv.
Источник [GigaAM](https://github.com/salute-developers/GigaAM/tree/323ca6982c2238f9a7dd728e769dce09e1bcb908)
и [модель v4_ctc](https://cdn.chatwm.opensmodel.sberdevices.ru/GigaAM/v4_ctc.ckpt)
опубликованы Сбером. Скрипт проверяет ревизию и SHA-256 исходных весов до экспорта.
Экспорт выполняется в изолированной среде. Дистрибутив не содержит PyTorch,
исходный checkpoint, образцы звука или средства обучения.

```powershell
$dir = Join-Path $env:TEMP ([guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $dir
git clone https://github.com/salute-developers/GigaAM.git "$dir\GigaAM"
git -C "$dir\GigaAM" checkout --detach 323ca6982c2238f9a7dd728e769dce09e1bcb908
curl.exe -fS https://cdn.chatwm.opensmodel.sberdevices.ru/GigaAM/v4_ctc.ckpt -o "$dir\v4_ctc.ckpt"
uv venv "$dir\build" --python 3.13
uv pip install --python "$dir\build" --index https://download.pytorch.org/whl/cpu torch==2.8.0+cpu torchaudio==2.8.0+cpu numpy==2.3.5 onnxruntime==1.23.2 onnx==1.19.1 hydra-core==1.3.2 omegaconf==2.3.0 soundfile==0.14.0 sentencepiece==0.2.3 tqdm==4.66.5
uv pip install --python "$dir\build" --target "$dir\payload\runtime" --no-deps numpy==2.3.5 onnxruntime==1.23.2
& "$dir\build\Scripts\python.exe" -I -B scripts/gigaam_pack.py "$dir" "$dir\WinDive-GigaAM-v4-x64.zip" --export
```

При пересборке байты ONNX и архива могут отличаться. До выпуска проверьте
содержимое нового пакета и результаты распознавания. Закрепите обе выведенные
контрольные суммы в src/freefall/live/gigaam.py и пересоберите MSI.
При изменении формата пакета используйте новую папку модели и отдельную миграцию.
ZIP включает GigaAM-LICENSE, файлы лицензии NumPy и уведомления ONNX Runtime.

## GigaAM license

MIT License

Copyright (c) 2026 Giga

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
