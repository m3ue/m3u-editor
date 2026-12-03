<?php

namespace App\Console\Commands;

use App\Jobs\RegenerateNetworkSchedule;
use App\Models\Network;
use Illuminate\Console\Command;

class RegenerateNetworkSchedulesCommand extends Command
{
    /**
     * The name and signature of the console command.
     *
     * @var string
     */
    protected $signature = 'networks:regenerate-schedules
                            {--force : Force regeneration even if not needed}
                            {--network= : Regenerate a specific network by ID}';

    /**
     * The console command description.
     *
     * @var string
     */
    protected $description = 'Regenerate programme schedules for networks that need it';

    /**
     * Execute the console command.
     */
    public function handle(): int
    {
        $force = $this->option('force');
        $networkId = $this->option('network');

        if ($networkId) {
            $network = Network::find($networkId);
            if (! $network) {
                $this->error("Network with ID {$networkId} not found.");

                return Command::FAILURE;
            }

            $this->regenerateNetwork($network, $force);

            return Command::SUCCESS;
        }

        // Get all enabled networks
        $networks = Network::where('enabled', true)->get();

        if ($networks->isEmpty()) {
            $this->info('No enabled networks found.');

            return Command::SUCCESS;
        }

        $regenerated = 0;
        $skipped = 0;

        foreach ($networks as $network) {
            if ($force || $network->needsScheduleRegeneration()) {
                $this->regenerateNetwork($network, $force);
                $regenerated++;
            } else {
                $this->line("  <comment>Skipped:</comment> {$network->name} (schedule still valid)");
                $skipped++;
            }
        }

        $this->newLine();
        $this->info("Completed: {$regenerated} queued, {$skipped} skipped.");

        return Command::SUCCESS;
    }

    /**
     * Queue the schedule generation for a single network (RegenerateNetworkSchedule logs the
     * programme count once it's generated).
     */
    protected function regenerateNetwork(Network $network, bool $force): void
    {
        $reason = $force ? 'forced' : 'schedule needed';

        RegenerateNetworkSchedule::dispatch($network->id, requested: true);

        $this->line("  <info>Queued:</info> {$network->name} ({$reason})");
    }
}
