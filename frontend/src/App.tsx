import {Navigate, Route, Routes} from 'react-router-dom';
import {DiscordPage} from './pages/DiscordPage';
import {FactoryFloorPage} from './pages/FactoryFloorPage';

export function App() {
  return (
    <Routes>
      <Route path="/" element={<FactoryFloorPage />} />
      <Route path="/discord" element={<DiscordPage />} />
      <Route path="*" element={<Navigate to="/" replace />} />
    </Routes>
  );
}
