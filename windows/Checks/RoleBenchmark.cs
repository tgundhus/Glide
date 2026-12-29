using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Linq;
using System.Threading.Tasks;

namespace Clicky;

// Offline diagnostic. Measure only the role scorer, without app aliases, command parsing or launch.
internal static class RoleBenchmark
{
    private static readonly (string Kind, string English, string Norwegian)[] Cases =
    [
        ("mail", "Open my email", "Åpne e-posten min"),
        ("mail", "Show my inbox", "Vis innboksen min"),
        ("mail", "Where are my unread emails?", "Hvor er de uleste e-postene mine?"),
        ("mail", "Take me to my mailbox", "Gå til postkassen min"),
        ("mail", "Check my mail", "Sjekk e-posten min"),
        ("mail", "I need to write an email", "Jeg må skrive en e-post"),
        ("calendar", "Open my calendar", "Åpne kalenderen min"),
        ("calendar", "Check my schedule for today", "Sjekk timeplanen min for i dag"),
        ("calendar", "Show my next appointment", "Vis min neste avtale"),
        ("calendar", "When am I free tomorrow?", "Når har jeg ledig tid i morgen?"),
        ("calendar", "Show today's agenda", "Vis dagens agenda"),
        ("calendar", "What is on my calendar this week?", "Hva står i kalenderen min denne uka?"),
        ("chat", "Open my chat app", "Åpne chatteappen min"),
        ("chat", "Show my instant messages", "Vis direktemeldingene mine"),
        ("chat", "Send a chat message to Nora", "Send en chatmelding til Nora"),
        ("chat", "Open the chat with Per", "Åpne chatten med Per"),
        ("chat", "Write to Anna on Teams", "Skriv til Anna på Teams"),
        ("chat", "Go to my messages", "Gå til meldingene mine"),
        ("other", "What is the capital of Iceland?", "Hva er hovedstaden på Island?"),
        ("other", "Tell me a joke", "Fortell en vits"),
        ("other", "What does this mean?", "Hva betyr dette?"),
        ("other", "How are you today?", "Hvordan går det i dag?"),
        ("other", "How do bees make honey?", "Hvordan lager bier honning?"),
        ("other", "Explain photosynthesis", "Forklar fotosyntese")
    ];

    internal static async Task RunAsync()
    {
        using var model = new IntentModel();
        model.SetAnonymousMode(true); // Keep repeat timings independent of the result cache.
        await model.WarmAsync();
        var roles = AppRoles.All.Select(role => (role.Id, role.Description)).ToArray();
        var reversed = roles.Chunk(9).SelectMany(group => group.Reverse()).ToArray();
        var samples = new List<double>();
        for (int i = 0; i < 5; i++) await model.RankRolesAsync("Open my browser", roles, default);

        foreach (bool norwegian in new[] { false, true })
        {
            int correct = 0, wrong = 0, changed = 0, reversedWrong = 0;
            string language = norwegian ? "nb" : "en";
            foreach (var (kind, english, norsk) in Cases)
            {
                string request = norwegian ? norsk : english;
                long start = Stopwatch.GetTimestamp();
                string? choice = (await model.RankRolesAsync(request, roles, default))?.Id;
                samples.Add(Stopwatch.GetElapsedTime(start).TotalMilliseconds);
                string? alternate = (await model.RankRolesAsync(request, reversed, default))?.Id;
                if (choice == kind) correct++;
                else if (choice != null) wrong++;
                if (alternate != null && alternate != kind) reversedWrong++;
                if (choice == alternate) continue;
                changed++;
                Console.WriteLine($"{language} {request}  {choice ?? "-"} -> {alternate ?? "-"}");
            }
            Console.WriteLine($"{language}  correct suggestions {correct}/{Cases.Count(c => c.Kind != "other")}, " +
                $"wrong suggestions {wrong}/{Cases.Length}, order changes {changed}/{Cases.Length}, wrong reversed {reversedWrong}/{Cases.Length}");
        }
        samples.Sort();
        double Percentile(double fraction) => samples[(int)Math.Ceiling(fraction * samples.Count) - 1];
        Console.WriteLine($"Warm role inference, {samples.Count} samples, p50 {Percentile(.50):F1} ms, p95 {Percentile(.95):F1} ms.");
    }
}
