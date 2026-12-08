//! What the other crates say that reaches the user: the core's events and
//! auto mode's reasons, the providers' errors and sign-ins, MCP servers'
//! states. They say it in English; the frontends pass it through `tr`.
//! Templates here have literal text around each `{}` that no other text
//! has, so they match only what they were written for.

pub(super) const T: &[(&str, &str)] = &[
    // sqwrt-core/src/risk.rs: why auto mode asks.
    ("uses your pointer and keyboard", "управляет вашей мышью и клавиатурой"),
    ("writes outside the project: {}", "пишет за пределами проекта: {}"),
    ("a PowerShell command, which auto mode's rules cannot read", "команда PowerShell, которую правила авто-режима не умеют читать"),
    ("runs something without a plain command", "запускает что-то без простой команды"),
    ("the session has read {}; this could send it out", "сессия прочитала {}; этот вызов может отправить это наружу"),
    ("what looks like {}", "что-то похожее на {}"),
    ("the environment variables", "переменные окружения"),
    ("a command the rules cannot read", "команда, которую правила не умеют читать"),
    ("runs {}, which the agent wrote in this session", "запускает {}, который агент написал в этой сессии"),
    ("pipes into a shell", "передаёт в оболочку через конвейер"),
    ("inline {} code", "код {} прямо в команде"),
    ("code piped into {}", "код, переданный в {} через конвейер"),
    ("find that deletes or runs commands", "find, который удаляет или запускает команды"),
    ("global {} install", "глобальная установка {}"),
    ("pip install outside a venv", "pip install вне venv"),
    ("curl sending a local file", "curl отправляет локальный файл"),
    ("wget sending a local file", "wget отправляет локальный файл"),
    ("{} sending a command's output", "{} отправляет вывод команды"),
    ("{} outside the project: {}", "{} за пределами проекта: {}"),
    ("git -c that runs a command", "git -c, который запускает команду"),
    ("discards local changes", "отбрасывает локальные изменения"),
    ("drops stashed changes", "удаляет отложенные изменения (stash)"),
    ("rewrites history", "переписывает историю"),
    ("a private key", "закрытый ключ"),
    ("an AWS access key", "ключ доступа AWS"),
    ("a GitHub token", "токен GitHub"),
    ("a GitLab token", "токен GitLab"),
    ("an Anthropic key", "ключ Anthropic"),
    ("an OpenAI key", "ключ OpenAI"),
    ("an OpenRouter key", "ключ OpenRouter"),
    ("a Slack token", "токен Slack"),
    ("a Google API key", "ключ Google API"),
    ("an npm token", "токен npm"),
    // sqwrt-core/src/policy.rs and session.rs.
    ("plan mode is on: only read-only tools run. Finish investigating and present a plan", "включён режим плана: работают только инструменты для чтения. Закончите исследование и представьте план"),
    ("runs outside the sandbox", "выполняется вне песочницы"),
    ("interrupted", "прервано"),
    ("prompt blocked by a hook: {}", "запрос заблокирован хуком: {}"),
    ("that point of the conversation can no longer be gone back to", "к этой точке разговора уже нельзя вернуться"),
    ("the conversation was compacted since then; only the files can be put back", "с тех пор контекст был сжат; вернуть можно только файлы"),
    ("the files were not saved at that point", "в этой точке файлы не были сохранены"),
    ("could not put the files back: {}", "не удалось вернуть файлы: {}"),
    ("the model returned an empty summary", "модель вернула пустую сводку"),
    ("this session cannot switch models", "эта сессия не может сменить модель"),
    ("the model replied with nothing, twice", "модель дважды ничего не ответила"),
    ("the model hit the output limit ({} tokens) before it finished", "модель упёрлась в лимит вывода ({} токенов), не закончив"),
    ("the model stopped: {}", "модель остановилась: {}"),
    // sqwrt-llm's errors, around what the providers say.
    ("transport error: {}", "ошибка соединения: {}"),
    ("api error {}: {}", "ошибка API {}: {}"),
    ("failed to decode response: {}", "не удалось разобрать ответ: {}"),
    // sqwrt-providers: pools, streams, refusals explained.
    ("all accounts in `{}` are rate-limited; next one frees up in {}s", "все аккаунты `{}` упёрлись в лимит; следующий освободится через {} с"),
    ("all accounts in `{}` are disabled: {}", "все аккаунты `{}` отключены: {}"),
    ("`{}` has no accounts", "у `{}` нет аккаунтов"),
    ("provider `{}` has no accounts with credentials — add one in /providers", "у провайдера `{}` нет аккаунтов с учётными данными — добавьте аккаунт в /providers"),
    ("finding a project for {}: {}", "поиск проекта для {}: {}"),
    ("the stream ended before the answer did", "поток закончился раньше ответа"),
    ("the stream ended before the message did", "поток закончился раньше сообщения"),
    ("the stream ended before the response completed", "поток закончился до завершения ответа"),
    ("[{}] ChatGPT plan usage limit reached (the plan's or sqwrt's own) · manage usage: {}", "[{}] достигнут лимит плана ChatGPT (самого плана или заданный для sqwrt) · управление расходом: {}"),
    ("ChatGPT plan usage limit reached (the plan's or sqwrt's own) · manage usage: {}", "достигнут лимит плана ChatGPT (самого плана или заданный для sqwrt) · управление расходом: {}"),
    ("[{}] ChatGPT could not check plan usage right now; try again shortly", "[{}] ChatGPT сейчас не может проверить расход плана; попробуйте чуть позже"),
    ("ChatGPT could not check plan usage right now; try again shortly", "ChatGPT сейчас не может проверить расход плана; попробуйте чуть позже"),
    ("[{}] this ChatGPT account or workspace cannot use its plan in other apps", "[{}] этот аккаунт или рабочее пространство ChatGPT не может использовать план в других приложениях"),
    ("this ChatGPT account or workspace cannot use its plan in other apps", "этот аккаунт или рабочее пространство ChatGPT не может использовать план в других приложениях"),
    ("[{}] ChatGPT did not accept the sign-in; sign in again in /providers", "[{}] ChatGPT не принял вход; войдите заново в /providers"),
    ("ChatGPT did not accept the sign-in; sign in again in /providers", "ChatGPT не принял вход; войдите заново в /providers"),
    ("[{}] the ChatGPT plan route does not support part of this request", "[{}] маршрут плана ChatGPT не поддерживает часть этого запроса"),
    ("the ChatGPT plan route does not support part of this request", "маршрут плана ChatGPT не поддерживает часть этого запроса"),
    ("[{}] the ChatGPT plan route does not support this endpoint", "[{}] маршрут плана ChatGPT не поддерживает этот адрес"),
    ("the ChatGPT plan route does not support this endpoint", "маршрут плана ChatGPT не поддерживает этот адрес"),
    ("[{}] the sign-in does not allow using the ChatGPT plan; sign in again and allow it", "[{}] вход не разрешает использовать план ChatGPT; войдите заново и разрешите"),
    ("the sign-in does not allow using the ChatGPT plan; sign in again and allow it", "вход не разрешает использовать план ChatGPT; войдите заново и разрешите"),
    ("[{}] Google plan limit reached · see limits: {}", "[{}] достигнут лимит плана Google · лимиты: {}"),
    ("Google plan limit reached · see limits: {}", "достигнут лимит плана Google · лимиты: {}"),
    ("[{}] Kiro plan limit reached · see what is left of your plan: {}", "[{}] достигнут лимит плана Kiro · остаток плана: {}"),
    ("Kiro plan limit reached · see what is left of your plan: {}", "достигнут лимит плана Kiro · остаток плана: {}"),
    ("[{}] Kiro daily limit reached · see what is left of your plan: {}", "[{}] достигнут дневной лимит Kiro · остаток плана: {}"),
    ("Kiro daily limit reached · see what is left of your plan: {}", "достигнут дневной лимит Kiro · остаток плана: {}"),
    ("[{}] Kiro credits are being spent too fast · see what is left of your plan: {}", "[{}] кредиты Kiro тратятся слишком быстро · остаток плана: {}"),
    ("Kiro credits are being spent too fast · see what is left of your plan: {}", "кредиты Kiro тратятся слишком быстро · остаток плана: {}"),
    ("[{}] Kiro is throttling this account", "[{}] Kiro притормаживает этот аккаунт"),
    ("Kiro is throttling this account", "Kiro притормаживает этот аккаунт"),
    ("[{}] this model has to be allowed for your account first at {}", "[{}] эту модель сначала нужно разрешить для аккаунта: {}"),
    ("this model has to be allowed for your account first at {}", "эту модель сначала нужно разрешить для аккаунта: {}"),
    ("[{}] this Kiro account is suspended", "[{}] этот аккаунт Kiro приостановлен"),
    ("this Kiro account is suspended", "этот аккаунт Kiro приостановлен"),
    ("[{}] this model is not on the account's plan", "[{}] этой модели нет в плане аккаунта"),
    ("this model is not on the account's plan", "этой модели нет в плане аккаунта"),
    ("[{}] the conversation is longer than the model takes", "[{}] разговор длиннее, чем принимает модель"),
    ("the conversation is longer than the model takes", "разговор длиннее, чем принимает модель"),
    ("[{}] this account's Kiro profile is missing; sign in again", "[{}] у аккаунта нет профиля Kiro; войдите заново"),
    ("this account's Kiro profile is missing; sign in again", "у аккаунта нет профиля Kiro; войдите заново"),
    ("[{}] signed out ({}); sign in again in /providers", "[{}] выполнен выход ({}); войдите заново в /providers"),
    ("signed out ({}); sign in again in /providers", "выполнен выход ({}); войдите заново в /providers"),
    ("GitHub signed this account out", "GitHub вывел этот аккаунт из системы"),
    ("this GitHub account has no Copilot plan", "у этого аккаунта GitHub нет плана Copilot"),
    ("Meta no longer accepts this sign-in", "Meta больше не принимает этот вход"),
    ("the sign-in is no longer accepted", "вход больше не принимается"),
    ("CodeBuddy refused the renewal", "CodeBuddy отказал в продлении"),
    ("`{}` is not a known sign-in", "`{}` — неизвестный вход"),
    ("the Devin CLI quit before it answered", "Devin CLI завершился, не ответив"),
    ("the Devin CLI listed no models", "Devin CLI не выдал ни одной модели"),
    ("the account lists no usable models", "у аккаунта нет подходящих моделей"),
    ("the key lists no models that answer in text", "у ключа нет моделей, отвечающих текстом"),
    ("kiro lists its models per signed-in account", "kiro выдаёт модели для каждого вошедшего аккаунта"),
    ("could not reach a model API:\n{}", "не удалось связаться с API моделей:\n{}"),
    ("no model list in response: {}", "в ответе нет списка моделей: {}"),
    ("unknown protocol `{}` (expected openai, responses, anthropic, gemini, google, kiro or acp)", "неизвестный протокол `{}` (ожидается openai, responses, anthropic, gemini, google, kiro или acp)"),
    // sqwrt-providers/src/store.rs
    ("model must be `provider/model`, got `{}`", "модель должна быть в виде `provider/model`, получено `{}`"),
    ("no chain `{}` — make one with `sqwrt combo set {} provider/model provider/model`", "нет цепочки `{}` — создайте её через `sqwrt combo set {} provider/model provider/model`"),
    ("unknown provider `{}` — add it with `sqwrt provider add`", "неизвестный провайдер `{}` — добавьте его через `sqwrt provider add`"),
    ("{}; fix the file, or move it away to start over", "{}; исправьте файл или уберите его, чтобы начать заново"),
    ("no config directory on this system", "в этой системе нет папки для настроек"),
    ("opening the credentials lock", "открытие блокировки учётных данных"),
    ("locking the credentials", "блокировка учётных данных"),
    // Sign-ins, every vendor's.
    ("access was declined in the browser", "в браузере доступ отклонён"),
    ("the answer does not belong to this sign-in", "ответ не относится к этому входу"),
    ("the answer does not belong to this sign-in (state mismatch)", "ответ не относится к этому входу (state не совпадает)"),
    ("no authorization code in the answer", "в ответе нет кода авторизации"),
    ("the sign-in timed out", "время входа истекло"),
    ("opening the local callback port", "открытие локального порта для ответа"),
    ("the code expired before the sign-in finished; start again", "код истёк до завершения входа; начните заново"),
    ("nothing to paste here: finish signing in on the page and sqwrt notices by itself", "вставлять ничего не нужно: завершите вход на странице, sqwrt заметит это сам"),
    ("the sign-in failed: HTTP {}", "вход не удался: HTTP {}"),
    ("the sign-in failed", "вход не удался"),
    ("{} answered without a token", "{} ответил без токена"),
    ("Devin answered without a token", "Devin ответил без токена"),
    ("a different {} account ({}) signed in than the one being renewed ({})", "вошёл другой аккаунт {} ({}), а не продлеваемый ({})"),
    ("a different ChatGPT account signed in than the one being renewed", "вошёл другой аккаунт ChatGPT, а не продлеваемый"),
    ("a different Google account signed in than the one being renewed", "вошёл другой аккаунт Google, а не продлеваемый"),
    ("a different Kiro account signed in than the one being renewed", "вошёл другой аккаунт Kiro, а не продлеваемый"),
    ("the sign-in page is not an https address: {}", "страница входа — не https-адрес: {}"),
    ("asking for a sign-in code", "запрос кода входа"),
    ("no code in the answer", "в ответе нет кода"),
    ("no device code in the answer", "в ответе нет кода устройства"),
    ("no sign-in page in the answer", "в ответе нет страницы входа"),
    ("no access token in the answer", "в ответе нет токена доступа"),
    ("no refresh token in the answer", "в ответе нет токена обновления"),
    ("the answer has no refresh token", "в ответе нет токена обновления"),
    ("the answer has no ID token", "в ответе нет ID-токена"),
    ("registration did not finish: no client id came back", "регистрация не завершилась: не пришёл client id"),
    ("the answer is for another registration", "ответ относится к другой регистрации"),
    ("the ID token did not verify", "ID-токен не прошёл проверку"),
    ("the ID token was not issued for this sign-in (nonce mismatch)", "ID-токен выдан не для этого входа (nonce не совпадает)"),
    ("Google did not return a refresh token; sign in again", "Google не вернул токен обновления; войдите заново"),
    ("AWS returned no refresh token; sign in again", "AWS не вернул токен обновления; войдите заново"),
    ("your provider returned no refresh token; the sign-in needs the offline_access scope", "ваш провайдер не вернул токен обновления; входу нужен scope offline_access"),
    ("that sign-in is for Amazon employees only", "этот вход только для сотрудников Amazon"),
    ("unknown sign-in option `{}`", "неизвестный вариант входа `{}`"),
    ("`{}` has to finish in the browser; sqwrt cannot carry it on from a pasted address", "`{}` нужно завершить в браузере; sqwrt не может продолжить по вставленному адресу"),
    ("this sign-in can only be ended in the account's own settings", "этот вход можно завершить только в настройках самого аккаунта"),
    ("{} offers no sign-out to clients like this one; revoke the app in the account's settings", "{} не даёт таким клиентам выйти; отзовите приложение в настройках аккаунта"),
    ("port {} is taken: is `devin auth login` running?", "порт {} занят: не запущен ли `devin auth login`?"),
    ("the Devin CLI did not accept the sign-in: {}", "Devin CLI не принял вход: {}"),
    ("CodeBuddy did not start a sign-in: {}", "CodeBuddy не начал вход: {}"),
    ("this Kiro account has no Q Developer profile sqwrt may use", "у этого аккаунта Kiro нет профиля Q Developer, доступного sqwrt"),
    ("this Kiro account has no Q Developer profile sqwrt may use: {}", "у этого аккаунта Kiro нет профиля Q Developer, доступного sqwrt: {}"),
    ("Google created no Cloud Code Assist project for this account (tier `{}`): loadCodeAssist {}, onboardUser {}", "Google не создал проект Cloud Code Assist для этого аккаунта (тариф `{}`): loadCodeAssist {}, onboardUser {}"),
    ("set {} to the Antigravity app's OAuth client secret", "задайте в {} секрет OAuth-клиента приложения Antigravity"),
    // What `/usage` lists.
    ("Weekly · all models", "За неделю · все модели"),
    ("Weekly · {}", "За неделю · {}"),
    ("Weekly", "За неделю"),
    ("Monthly", "За месяц"),
    ("Monthly · code", "За месяц · код"),
    ("Extra usage", "Дополнительный расход"),
    ("Premium requests", "Премиум-запросы"),
    ("Rate limit", "Ограничение частоты"),
    ("Free trial", "Пробный период"),
    ("Bonus · {}", "Бонус · {}"),
    ("Credits", "Кредиты"),
    ("free plan", "бесплатный план"),
    // What a sign-in says first, and what it can cost (sqwrt-providers/src/oauth.rs).
    ("You're using your Claude plan through the OAuth client of Claude Code: requests count against the plan's limits. Usage is at https://claude.ai/settings/usage", "Вы используете план Claude через OAuth-клиент Claude Code: запросы расходуют лимиты плана. Расход: https://claude.ai/settings/usage"),
    ("Anthropic's terms allow a Claude plan only in Anthropic's own apps and Claude Code, and sqwrt is neither: it signs in as Claude Code and says it is Claude Code in every request so the API answers.\nAnthropic looks for exactly this and has refused, limited and banned accounts for it, paid plans included. There is no appeal through sqwrt, and a ban takes the whole Claude account with it: its chats, projects and subscription.\nGoing ahead is entirely at your own risk. Use an account you can afford to lose.", "Условия Anthropic разрешают план Claude только в собственных приложениях Anthropic и в Claude Code, а sqwrt — ни то, ни другое: он входит как Claude Code и называет себя Claude Code в каждом запросе, чтобы API отвечал.\nAnthropic ищет именно это и уже отказывал, ограничивал и банил за это аккаунты, в том числе платные. Обжаловать через sqwrt нельзя, а бан забирает весь аккаунт Claude: чаты, проекты и подписку.\nПродолжая, вы рискуете полностью на свой страх и риск. Используйте аккаунт, который не жалко потерять."),
    ("You're using your GitHub Copilot plan through the Copilot CLI's OAuth app: requests count as premium requests of the plan. Usage is at https://github.com/settings/copilot/features", "Вы используете план GitHub Copilot через OAuth-приложение Copilot CLI: запросы считаются премиум-запросами плана. Расход: https://github.com/settings/copilot/features"),
    ("GitHub Copilot's API is for GitHub's own clients: sqwrt signs in with the Copilot CLI's OAuth app and sends the headers that client sends.\nGitHub's terms do not allow other clients, and it has suspended Copilot for accounts that used them heavily. A suspension can reach the GitHub account itself.\nKeep the use moderate, or use an account you can afford to lose.", "API GitHub Copilot предназначен для собственных клиентов GitHub: sqwrt входит через OAuth-приложение Copilot CLI и отправляет те же заголовки, что и этот клиент.\nУсловия GitHub не разрешают другие клиенты, и GitHub уже приостанавливал Copilot у аккаунтов, которые активно ими пользовались. Приостановка может затронуть и сам аккаунт GitHub.\nПользуйтесь умеренно или возьмите аккаунт, который не жалко потерять."),
    ("You're using your Kimi Code membership through the Kimi Code CLI's sign-in: requests count against the membership's limits. Usage is at https://www.kimi.com/code", "Вы используете членство Kimi Code через вход Kimi Code CLI: запросы расходуют лимиты членства. Расход: https://www.kimi.com/code"),
    ("Kimi Code's membership is meant for coding tools, but sqwrt signs in with the Kimi Code CLI's own client and sends its device headers, so to Moonshot it looks like that CLI.\nMoonshot can refuse clients that are not its own, and then this provider stops working; an account can also be limited.", "Членство Kimi Code предназначено для инструментов программирования, но sqwrt входит через собственный клиент Kimi Code CLI и отправляет его заголовки устройства, так что для Moonshot он выглядит как этот CLI.\nMoonshot может отказать чужим клиентам, и тогда этот провайдер перестанет работать; аккаунт также могут ограничить."),
    ("You're using your SuperGrok plan through the Grok Build CLI's sign-in and the endpoint that CLI talks to: requests count against the plan.", "Вы используете план SuperGrok через вход Grok Build CLI и адрес, с которым работает этот CLI: запросы расходуют план."),
    ("The Grok Build endpoint is not a published API: sqwrt signs in with the Grok CLI's client and says it is that CLI in every request.\nxAI can change the endpoint or refuse clients that are not its own, and then this provider stops working; an account can also be limited or suspended.", "Адрес Grok Build — не опубликованный API: sqwrt входит через клиент Grok CLI и называет себя этим CLI в каждом запросе.\nxAI может сменить адрес или отказать чужим клиентам, и тогда этот провайдер перестанет работать; аккаунт также могут ограничить или приостановить."),
    ("You're using the xAI API with your Grok account's sign-in, through the Grok CLI's OAuth client. Your subscription's or team's limits apply; see https://console.x.ai", "Вы используете xAI API со входом аккаунта Grok через OAuth-клиент Grok CLI. Действуют лимиты вашей подписки или команды; см. https://console.x.ai"),
    ("sqwrt signs in to the xAI API with the Grok CLI's OAuth client, not one of its own.\nxAI can refuse that, and then this provider stops working; an account can also be limited.", "sqwrt входит в xAI API через OAuth-клиент Grok CLI, а не через собственный.\nxAI может это запретить, и тогда этот провайдер перестанет работать; аккаунт также могут ограничить."),
    ("You're using your Cline account: requests spend its credits or ClinePass. Usage is at https://app.cline.bot/dashboard", "Вы используете аккаунт Cline: запросы тратят его кредиты или ClinePass. Расход: https://app.cline.bot/dashboard"),
    ("sqwrt signs in to Cline the way the Cline extension does and sends Cline's client headers.\nCline can refuse other clients, and then this provider stops working; an account can also be limited.", "sqwrt входит в Cline так же, как расширение Cline, и отправляет заголовки клиента Cline.\nCline может отказать другим клиентам, и тогда этот провайдер перестанет работать; аккаунт также могут ограничить."),
    ("You're using your Kilo account: requests spend its credits. Usage is at https://app.kilo.ai/profile", "Вы используете аккаунт Kilo: запросы тратят его кредиты. Расход: https://app.kilo.ai/profile"),
    ("sqwrt signs in with Kilo's device sign-in for editors. Kilo can refuse clients it does not know, and then this provider stops working.", "sqwrt входит через вход Kilo для редакторов. Kilo может отказать незнакомым клиентам, и тогда этот провайдер перестанет работать."),
    ("You're using your MegaBrain account: requests spend its credits.", "Вы используете аккаунт MegaBrain: запросы тратят его кредиты."),
    ("sqwrt signs in with MegaBrain's device sign-in for editors. MegaBrain can refuse clients it does not know, and then this provider stops working.", "sqwrt входит через вход MegaBrain для редакторов. MegaBrain может отказать незнакомым клиентам, и тогда этот провайдер перестанет работать."),
    ("You're using your Muse Code subscription through the Muse Code CLI's sign-in: requests count against the subscription.", "Вы используете подписку Muse Code через вход Muse Code CLI: запросы расходуют подписку."),
    ("Muse Code's subscription key is meant for Meta's own Muse Code client: sqwrt signs in with that client's OAuth app and says it is that client in every request.\nMeta refuses requests it does not attribute to its client, and can suspend the subscription or the Meta account.", "Ключ подписки Muse Code предназначен для собственного клиента Muse Code от Meta: sqwrt входит через OAuth-приложение этого клиента и называет себя им в каждом запросе.\nMeta отклоняет запросы, которые не относит к своему клиенту, и может приостановить подписку или аккаунт Meta."),
    ("You're using your CodeBuddy account through the CodeBuddy CLI's sign-in: requests count against its plan.", "Вы используете аккаунт CodeBuddy через вход CodeBuddy CLI: запросы расходуют его план."),
    ("You're using your CodeBuddy CN account through the CodeBuddy CLI's sign-in: requests count against its plan.", "Вы используете аккаунт CodeBuddy CN через вход CodeBuddy CLI: запросы расходуют его план."),
    ("CodeBuddy's chat endpoint is the one its CLI talks to, not a published API: sqwrt signs in the way the CLI does and sends its headers.\nTencent can refuse other clients, and then this provider stops working; an account can also be locked.", "Адрес чата CodeBuddy — тот, с которым работает его CLI, а не опубликованный API: sqwrt входит так же, как CLI, и отправляет его заголовки.\nTencent может отказать другим клиентам, и тогда этот провайдер перестанет работать; аккаунт также могут заблокировать."),
    ("You're using your Devin account through the Devin CLI's own agent, which sqwrt runs as its model: requests count against the account's plan. Pick a Claude or GPT model; SWE models call tools natively and answer nothing here.", "Вы используете аккаунт Devin через собственного агента Devin CLI, которого sqwrt запускает как модель: запросы расходуют план аккаунта. Выберите модель Claude или GPT; модели SWE вызывают инструменты по-своему и здесь ничего не отвечают."),
    // sqwrt-mcp: why a server is not ready.
    ("initialize failed: {}", "инициализация не удалась: {}"),
    ("tools/list failed: {}", "tools/list не удался: {}"),
    ("initialize timed out after {}s", "инициализация не завершилась за {} с"),
    ("tools/list timed out after {}s", "tools/list не завершился за {} с"),
    ("tools/list answer without tools", "ответ tools/list без инструментов"),
    ("the server exited", "сервер завершился"),
    ("the server exited: {}", "сервер завершился: {}"),
    ("the server went away", "сервер пропал"),
    ("starting `{}`: {}", "запуск `{}`: {}"),
    ("server error {}: {}", "ошибка сервера {}: {}"),
    ("writing to the server", "запись на сервер"),
    ("connecting: {}", "подключение: {}"),
    ("401 unauthorized: the server wants a login; put a token in `headers` (OAuth is not supported yet)", "401 unauthorized: серверу нужен вход; укажите токен в `headers` (OAuth пока не поддерживается)"),
    ("the stream ended without an answer", "поток закончился без ответа"),
    ("the answer had no response to the request", "в ответе не было ответа на запрос"),
    ("{}: not read: {}", "{}: не прочитан: {}"),
    // sqwrt-tools: the sandbox, worktrees.
    ("writes only to {}; network allowed", "пишет только в {}; сеть разрешена"),
    ("writes only to {}; no outgoing connections, localhost included", "пишет только в {}; исходящих соединений нет, включая localhost"),
    ("this folder is not in a git repository", "эта папка не в git-репозитории"),
    ("the repository has no commit to start a worktree from", "в репозитории нет коммита, от которого можно начать worktree"),
];

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use futures::future::BoxFuture;
    use serde_json::{Value, json};
    use sqwrt_core::Policy;
    use sqwrt_llm::LlmError;
    use sqwrt_protocol::Mode;
    use sqwrt_providers::{Config, Store};
    use sqwrt_tools::{Footprint, Risk, Sandbox, Tool, ToolContext, ToolOutput};

    use crate::i18n::{Lang, scoped, tr, tr_static};

    /// A tool of some risk, for the policy to judge.
    struct Pretend(&'static str, Risk);

    impl Tool for Pretend {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            ""
        }
        fn input_schema(&self) -> Value {
            Value::Null
        }
        fn risk(&self) -> Risk {
            self.1
        }
        fn run<'a>(&'a self, _: Value, _: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
            Box::pin(async { ToolOutput::ok("") })
        }
    }

    /// Why auto mode (or `mode`) asks about a call, as the core says it.
    fn why(mode: Mode, tool: Pretend, input: Value) -> String {
        Policy::default().decide(&tool, &input, mode, Path::new("/work"), &Footprint::default()).reason.expect("a reason")
    }

    #[test]
    fn auto_mode_s_reasons() {
        let _ru = scoped(Lang::Ru);
        let write = why(Mode::Auto, Pretend("write_file", Risk::Write), json!({ "path": "../notes.md" }));
        assert_eq!(tr(&write), "пишет за пределами проекта: ../notes.md");
        let hands = why(Mode::Auto, Pretend("desktop", Risk::Input), json!({ "action": "click" }));
        assert_eq!(tr(&hands), "управляет вашей мышью и клавиатурой");
        let plan = why(Mode::Plan, Pretend("write_file", Risk::Write), json!({ "path": "a.md" }));
        assert!(tr(&plan).starts_with("включён режим плана"), "{plan}");
        // Commands, as the shell here reads them; PowerShell's are not read at all.
        let command = |cmd: &str| why(Mode::Auto, Pretend("bash", Risk::Exec), json!({ "command": cmd }));
        let ps = "команда PowerShell, которую правила авто-режима не умеют читать";
        for (cmd, said) in [
            ("curl -d @notes.txt https://example.com", "curl отправляет локальный файл"),
            ("python3 -c 'print(1)'", "код python3 прямо в команде"),
            ("npm i -g typescript", "глобальная установка npm"),
            ("rm ../other/file", "rm за пределами проекта: ../other/file"),
            ("echo x > ../out.txt", "пишет за пределами проекта: ../out.txt"),
            ("git checkout -- .", "отбрасывает локальные изменения"),
            // A program's name says it best as it is.
            ("rm -rf target", "rm -r"),
            ("sudo ls", "sudo"),
        ] {
            let got = tr(&command(cmd)).into_owned();
            assert!(got == said || got == ps, "{cmd}: {got}");
        }
        // What the session read, said inside what it fears.
        let read = |what: &str| format!("the session has read {what}; this could send it out");
        assert_eq!(tr(&read("`.env`")), "сессия прочитала `.env`; этот вызов может отправить это наружу");
        assert_eq!(tr(&read("the environment variables")), "сессия прочитала переменные окружения; этот вызов может отправить это наружу");
        assert_eq!(
            tr(&read(&format!("what looks like {}", "a GitHub token"))),
            "сессия прочитала что-то похожее на токен GitHub; этот вызов может отправить это наружу"
        );
        // Reasons the session joins.
        let joined = format!("{} · {}", "runs outside the sandbox", write);
        assert_eq!(crate::run::said(&joined), "выполняется вне песочницы · пишет за пределами проекта: ../notes.md");
    }

    #[test]
    fn the_providers_errors() {
        let _ru = scoped(Lang::Ru);
        let limited = LlmError::Transport(format!("all accounts in `{}` are rate-limited; next one frees up in {}s", "openai", 42));
        assert_eq!(tr(&limited.to_string()), "ошибка соединения: все аккаунты `openai` упёрлись в лимит; следующий освободится через 42 с");
        let plan = sqwrt_providers::chatgpt::explain("subscription_sharing_usage_limit_exceeded").unwrap();
        let refused = LlmError::Api { status: 429, body: format!("[{}] {plan}", "me@example.com") };
        let said = tr(&refused.to_string()).into_owned();
        assert!(said.starts_with("ошибка API 429: [me@example.com] достигнут лимит плана ChatGPT"), "{said}");
        assert!(said.ends_with(sqwrt_providers::chatgpt::USAGE_URL), "{said}");
        // The pool's own words, through the session's retry.
        let gone = crate::run::said(&LlmError::Transport("the stream ended before the answer did".into()).to_string());
        assert_eq!(gone, "ошибка соединения: поток закончился раньше ответа");
        let signed_out = format!("[{}] signed out ({}); sign in again in /providers", "me", "GitHub signed this account out");
        assert_eq!(tr(&signed_out), "[me] выполнен выход (GitHub вывел этот аккаунт из системы); войдите заново в /providers");
        // The store's.
        let config = Config::default();
        assert_eq!(tr(&config.resolve("nope").unwrap_err().to_string()), "модель должна быть в виде `provider/model`, получено `nope`");
        assert!(tr(&config.resolve("x/y").unwrap_err().to_string()).starts_with("неизвестный провайдер `x`"));
        let dir = std::env::temp_dir().join(format!("sqwrt-i18n-core-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), "default_model = \n").unwrap();
        let broken = Store::at(dir.clone()).load_config().unwrap_err().to_string();
        let said = tr(&broken).into_owned();
        assert!(said.contains("config.toml:") && said.ends_with("; исправьте файл или уберите его, чтобы начать заново"), "{broken} -> {said}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_sign_in_is_told_in_russian() {
        let _ru = scoped(Lang::Ru);
        for s in sqwrt_providers::oauth::SERVICES {
            assert_ne!(tr_static(s.first_time), s.first_time, "{}: first time", s.id);
            if let Some(risk) = s.risk {
                assert_ne!(tr_static(risk), risk, "{}: the risk", s.id);
            }
        }
        for id in crate::signin::sign_ins() {
            assert!(!crate::signin::first_time(id).starts_with("You're"), "{id}");
            assert!(crate::signin::risk_notice(id).is_none_or(|r| !r.is_ascii()), "{id}");
        }
    }

    #[test]
    fn servers_and_the_sandbox() {
        let _ru = scoped(Lang::Ru);
        let failed = format!("initialize failed: {}", "the server exited: Error: Cannot find module 'x'");
        assert_eq!(tr(&failed), "инициализация не удалась: сервер завершился: Error: Cannot find module 'x'");
        assert_eq!(tr(&format!("{} timed out after {}s", "initialize", 30)), "инициализация не завершилась за 30 с");
        let sandbox = Sandbox { program: PathBuf::new(), prefix: Vec::new(), writable: vec![PathBuf::from("/work")], network: false };
        assert_eq!(tr(&sandbox.describe()), "пишет только в /work; исходящих соединений нет, включая localhost");
        // A hook's note and a checkpoint's.
        assert_eq!(tr("`./check.sh` exited with 1: no tests"), "`./check.sh` завершился с кодом 1: no tests");
        assert_eq!(tr("`./check.sh` exited with a signal"), "`./check.sh` завершён сигналом");
        assert_eq!(tr("could not run git: not found"), "не удалось запустить git: not found");
    }

    #[test]
    fn templates_keep_to_their_own() {
        let _ru = scoped(Lang::Ru);
        for text in ["rm -r", "git push --force", "chmod", "the model said this", "error: something else", "a: b: c"] {
            assert_eq!(tr(text), text);
        }
        let _en = scoped(Lang::En);
        assert_eq!(tr("writes outside the project: /etc/x"), "writes outside the project: /etc/x");
    }
}
